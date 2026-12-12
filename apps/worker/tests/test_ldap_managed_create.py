from __future__ import annotations

from datetime import UTC, datetime
from types import SimpleNamespace
from typing import Any
from unittest.mock import AsyncMock, call
from uuid import uuid4

import pytest
import urm_access.plugin as access
import urm_directory_ldap.user_create as native
from pydantic import SecretStr, ValidationError
from urm_directory_ldap import plugin
from urm_directory_ldap.resource_read import observed_resource

from urm_worker.plugins import ActionContext, loader
from urm_worker.plugins.loader import _inspect_plugin
from urm_worker.plugins.manifest import Manifest
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceFreshness,
    ResourceObject,
    ResourceOperationResult,
    ResourceRef,
    validate_resource_actions,
)


def _input() -> dict[str, Any]:
    return {
        "config": {
            "dialect": "openldap",
            "mode": "ldaps",
            "hosts": ["example.test"],
            "base_dn": "dc=example,dc=test",
            "bind_dn": "cn=bind,dc=example,dc=test",
            "bind_password_ref": "secret://bind",
            "allow_writes": True,
        },
        "request": {
            "target": {
                "kind": "collection",
                "ref": {"source_id": str(uuid4()), "resource_type": "user"},
            },
            "operation": "create",
            "required_guarantee": "create",
            "values": {
                "login_names": ["sample"],
                "given_names": ["Sample"],
                "surnames": ["User"],
                "mail_addresses": ["sample@example.test"],
                "password": "secret://initial",
            },
        },
    }


def test_manifest_create_is_managed_and_rejects_old_shape(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setitem(
        loader._IDENTITIES,
        "ldap-test",
        SimpleNamespace(digest="sha256:" + "0" * 64, distribution_version=None),
    )
    manifest = _inspect_plugin("ldap-test", plugin)
    monkeypatch.setitem(
        loader._IDENTITIES,
        "access-test",
        SimpleNamespace(digest="sha256:" + "0" * 64, distribution_version=None),
    )
    access_manifest = _inspect_plugin("access-test", access)
    validate_resource_actions(Manifest(plugins=(manifest, access_manifest)))
    action = next(item for item in manifest.actions if item.name == "directory.create_user")
    assert action.inputs is plugin.LdapCreateInput
    with pytest.raises(ValidationError):
        action.inputs.model_validate({"source": {}, "login": "sample", "password": "plain"})


def test_user_projection_marks_password_redacted() -> None:
    identifier = str(uuid4())
    result = observed_resource(
        {
            "type": "searchResEntry",
            "dn": "uid=sample,dc=example,dc=test",
            "attributes": {"objectClass": ["inetOrgPerson"]},
            "raw_attributes": {"entryUUID": [identifier.encode()]},
        },
        plugin.LdapConfig.model_validate(_input()["config"]),
        uuid4(),
        "user",
        datetime.now(UTC),
    )
    assert "password" in result.redacted_fields
    assert "password" not in result.attributes


@pytest.mark.asyncio
@pytest.mark.parametrize("bad", ["target", "guarantee", "version", "field", "password", "missing"])
async def test_bad_create_rejected_before_secrets(bad: str) -> None:
    data = _input()
    request = data["request"]
    if bad == "target":
        request["target"]["kind"] = "object"
        request["target"]["ref"]["external_id"] = str(uuid4())
    elif bad == "guarantee":
        request["required_guarantee"] = "backend_atomic"
    elif bad == "version":
        request["preconditions"] = {"version": "1"}
    elif bad == "field":
        request["values"]["dn"] = "cn=bad"
    elif bad == "password":
        request["values"]["password"] = "plaintext"
    else:
        del request["values"]["surnames"]
    resolver = AsyncMock()
    action_context = ActionContext(secret_resolver=resolver)
    ldap_create_input = plugin.LdapCreateInput.model_validate(data)
    with pytest.raises(ResourceError):
        await plugin.create_user(action_context, ldap_create_input)
    resolver.assert_not_awaited()


@pytest.mark.asyncio
async def test_create_propagates_resource_and_resolves_references_once(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    data = _input()
    inp = plugin.LdapCreateInput.model_validate(data)
    identifier = str(uuid4())
    resource = ResourceObject(
        ref=ResourceRef(
            source_id=inp.request.target.ref.source_id, resource_type="user", external_id=identifier
        ),
        attributes={"id": identifier},
        redacted_fields=("password",),
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )
    create = AsyncMock(return_value=resource)
    monkeypatch.setattr(native, "create_user", create)
    resolver = AsyncMock(side_effect=[SecretStr("bind-value"), SecretStr("password-value")])
    result = await plugin.create_user(ActionContext(secret_resolver=resolver), inp)
    assert isinstance(result, ResourceOperationResult)
    assert result.status == "applied"
    assert result.resource == resource
    assert resolver.await_args_list == [call("secret://bind"), call("secret://initial")]
    assert create.await_count == 1
    assert "password-value" not in result.model_dump_json()
    assert "secret://initial" not in result.model_dump_json()


@pytest.mark.asyncio
async def test_create_unknown_is_not_retried(monkeypatch: pytest.MonkeyPatch) -> None:
    create = AsyncMock(side_effect=ResourceError("effect_unknown"))
    monkeypatch.setattr(native, "create_user", create)
    resolver = AsyncMock(return_value=SecretStr("fixture"))
    action_context = ActionContext(secret_resolver=resolver)
    ldap_create_input = plugin.LdapCreateInput.model_validate(_input())
    with pytest.raises(ResourceError) as error:
        await plugin.create_user(action_context, ldap_create_input)
    assert error.value.code == "effect_unknown"
    assert create.await_count == 1
