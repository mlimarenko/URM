"""Managed same-parent user rename: descriptor, dispatch and native outcome proof."""

from __future__ import annotations

from datetime import UTC, datetime
from typing import Any
from unittest.mock import AsyncMock
from uuid import UUID

import ldap3
import pytest
from urm_directory_ldap import plugin, user_rename
from urm_directory_ldap.resource_read import RESOURCE_SPEC, observed_resource

from urm_worker.plugins import ActionContext, Secret, SecretRef
from urm_worker.plugins.loader import find_action
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceFreshness,
    ResourceObject,
    ResourceOperationRequest,
    ResourceOperationResult,
    ResourceRef,
)

ID = "550e8400-e29b-41d4-a716-446655440000"
OTHER_ID = "6f1c2b3a-4d5e-4f60-8192-a3b4c5d6e7f8"
REF = ResourceRef(source_id=UUID(int=1), resource_type="user", external_id=ID)
BIND_DN = "cn=service,dc=example,dc=com"


def _config(*, dialect: str = "openldap", enabled: bool = True) -> plugin.LdapConfig:
    return plugin.LdapConfig.model_validate(
        {
            "dialect": dialect,
            "mode": "ldaps",
            "hosts": ["unused"],
            "base_dn": "dc=example,dc=com",
            "bind_dn": BIND_DN,
            "bind_password_ref": "unused",
            "allow_writes": enabled,
        }
    )


def _request(name: str = "renamed", version: str = "one") -> ResourceOperationRequest:
    return ResourceOperationRequest.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": "rename",
            "required_guarantee": "backend_atomic",
            "values": {"name": name},
            "preconditions": {"version": version},
        }
    )


def _entry(
    *,
    dn: str = "uid=user,dc=example,dc=com",
    revision: str = "one",
    identity: str = ID,
    uid: str = "user",
) -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": dn,
        "attributes": {
            "objectClass": ["top", "inetOrgPerson"],
            "uid": [uid],
            "cn": [uid],
            "mail": [f"{uid}@example.org"],
        },
        "raw_attributes": {"entryUUID": [identity.encode()], "entryCSN": [revision.encode()]},
    }


def _record(dn: str, **attributes: object) -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": dn,
        "attributes": dict(attributes),
        "raw_attributes": {
            key: [value if isinstance(value, bytes) else str(value).encode()]
            for key, value in attributes.items()
        },
    }


class _Connection:
    def __init__(
        self,
        *,
        before: dict[str, Any],
        after: dict[str, Any] | None,
        supported: bool = True,
        bind_identity: UUID | None = None,
    ) -> None:
        self.strategy_type = ldap3.SYNC
        self.bound = True
        self.auto_referrals = True
        self.result: dict[str, Any] = {"result": 0}
        self.response: list[dict[str, Any]] = []
        self.unbound = False
        self.search_calls: list[tuple[str, str]] = []
        self.modify_dn_calls: list[dict[str, Any]] = []
        self._entries = [before] + ([after] if after is not None else [])
        self.result_code = 0
        control = b"1.3.6.1.1.12" if supported else b"1.2.840.113556.1.4.319"
        self._root = {
            "type": "searchResEntry",
            "dn": "",
            "attributes": {"supportedControl": [control.decode()]},
            "raw_attributes": {"supportedControl": [control]},
        }
        self._bind = _record(BIND_DN, entryUUID=str(bind_identity or UUID(int=999)).encode())
        self.acknowledged = True

    def search(self, base: str, ldap_filter: str, **kwargs: object) -> bool:
        del kwargs
        self.search_calls.append((base, ldap_filter))
        if base == "":
            self.response = [self._root]
        elif base == BIND_DN:
            self.response = [self._bind]
        else:
            self.response = [self._entries.pop(0)]
        self.result = {"result": 0}
        return True

    def modify_dn(
        self,
        dn: str,
        rdn: str,
        *,
        delete_old_dn: bool,
        new_superior: str,
        controls: list[object],
    ) -> bool:
        self.modify_dn_calls.append(
            {
                "dn": dn,
                "rdn": rdn,
                "delete_old_dn": delete_old_dn,
                "new_superior": new_superior,
                "controls": controls,
            }
        )
        self.result = {"result": self.result_code}
        return self.acknowledged

    def unbind(self) -> None:
        self.unbound = True


def _native(monkeypatch: pytest.MonkeyPatch, conn: _Connection) -> _Connection:
    monkeypatch.setattr(user_rename, "_connect", lambda *_args: conn)
    return conn


def test_descriptor_declares_one_managed_rename_operation() -> None:
    user = next(item for item in RESOURCE_SPEC.types if item.name == "user")
    rename = next(item for item in user.operations if item.name == "rename")
    assert rename.action == "directory.rename_user_managed"
    assert rename.guarantee == "backend_atomic"
    assert rename.target == "object"
    assert rename.effect == "write"
    assert rename.attributes == ("name",)
    attributes = {item.name: item for item in user.attributes}
    assert attributes["name"].mutation_class == "ordinary"
    assert attributes["name"].mutable
    assert attributes["login_names"].mutation_class == "protected"


def test_real_loader_registers_the_typed_action() -> None:
    spec = find_action("directory.rename_user_managed")
    assert spec.inputs is plugin.LdapRenameInput
    assert spec.outputs is ResourceOperationResult
    assert spec.inputs.model_fields["config"].annotation is plugin.LdapConfig
    assert not spec.form_check


@pytest.mark.asyncio
async def test_registered_action_dispatches_the_typed_request(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    observation = ResourceObject(
        ref=REF,
        attributes={"id": ID, "dn": "uid=renamed,dc=example,dc=com", "name": "renamed"},
        version="two",
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )
    native = AsyncMock(return_value=(observation, ("name",)))
    monkeypatch.setattr(user_rename, "rename_user", native)
    spec = find_action("directory.rename_user_managed")
    result = await spec.invoke(
        ActionContext(secret_resolver=AsyncMock()),
        {
            "request": _request().model_dump(mode="json"),
            "config": _config().model_dump(mode="json"),
        },
    )
    assert isinstance(result, ResourceOperationResult)
    assert result.status == "applied"
    assert result.changed_attributes == ("name",)
    assert result.resource is observation
    await_args = native.await_args
    assert await_args is not None
    assert await_args.args[2] == REF
    assert await_args.args[3] == "one"


def test_observed_operations_advertise_rename_only_on_the_atomic_openldap_path() -> None:
    context = (str(UUID(int=101)), str(UUID(int=102)))

    def observed(dialect: str) -> ResourceObject:
        record = _entry()
        if dialect == "active_directory":
            record["attributes"]["objectClass"] = ["top", "user"]
            record["attributes"]["sAMAccountName"] = ["user"]
            del record["attributes"]["uid"]
            record["raw_attributes"] = {
                "objectGUID": [UUID(ID).bytes_le],
                "uSNChanged": [b"1"],
            }
        return observed_resource(
            record,
            _config(dialect=dialect),
            UUID(int=1),
            "user",
            datetime.now(UTC),
            context=context if dialect == "active_directory" else None,
        )

    assert "rename" in observed("openldap").supported_operations
    assert "rename" not in observed("active_directory").supported_operations
    assert (
        "rename"
        not in observed_resource(
            _entry(),
            _config(enabled=False),
            UUID(int=1),
            "user",
            datetime.now(UTC),
        ).supported_operations
    )


def test_search_attributes_follow_the_configured_rdn_attribute(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    attrs = _config().dialect_attributes.model_copy(update={"user_rdn_attribute": "customRdn"})
    monkeypatch.setitem(plugin._DIALECT_ATTRIBUTES, "openldap", attrs)
    assert "customRdn" in _user_attributes_of(_config())


def _user_attributes_of(source: plugin.LdapConfig) -> list[str]:
    from urm_directory_ldap.resource_read import _attributes  # noqa: PLC0415 - private search list

    return _attributes(source, "user")


def test_successful_modifydn_is_assertion_guarded_and_uuid_readback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(
        monkeypatch,
        _Connection(
            before=_entry(),
            after=_entry(dn="uid=renamed,dc=example,dc=com", revision="two", uid="renamed"),
        ),
    )
    result, changed = user_rename._rename_sync(_config(), "secret", REF, "one", {"name": "renamed"})
    assert changed == ("name",)
    assert result.ref == REF
    assert result.version == "two"
    assert result.attributes["name"] == "renamed"
    assert len(conn.modify_dn_calls) == 1
    call = conn.modify_dn_calls[0]
    assert call["dn"] == "uid=user,dc=example,dc=com"
    assert call["rdn"] == "uid=renamed"
    assert call["new_superior"] == "dc=example,dc=com"
    assert call["delete_old_dn"] is True
    control = call["controls"][0]
    assert str(control["controlType"]) == "1.3.6.1.1.12"
    assert bool(control["criticality"])
    assert all(
        term in bytes(control["controlValue"])
        for term in (b"entryUUID", b"entryCSN", b"inetOrgPerson")
    )
    assert conn.unbound


def test_stale_version_refuses_before_modifydn(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _native(monkeypatch, _Connection(before=_entry(revision="two"), after=None))
    source_config = _config()
    with pytest.raises(ResourceError, match="conflict"):
        user_rename._rename_sync(source_config, "secret", REF, "one", {"name": "renamed"})
    assert not conn.modify_dn_calls


def test_wrong_identity_refuses_before_modifydn(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _native(
        monkeypatch,
        _Connection(before=_entry(identity=OTHER_ID), after=None),
    )
    source_config = _config()
    with pytest.raises(ResourceError, match="conflict"):
        user_rename._rename_sync(source_config, "secret", REF, "one", {"name": "renamed"})
    assert not conn.modify_dn_calls


def test_target_that_is_the_bind_identity_refuses_before_modifydn(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(
        monkeypatch,
        _Connection(before=_entry(), after=None, bind_identity=UUID(ID)),
    )
    source_config = _config()
    with pytest.raises(ResourceError, match="conflict") as failure:
        user_rename._rename_sync(source_config, "secret", REF, "one", {"name": "renamed"})
    assert failure.value.effect == "not_applied"
    assert not conn.modify_dn_calls
    assert conn.unbound


@pytest.mark.asyncio
async def test_bind_identity_refusal_resolves_only_the_bind_secret(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(
        monkeypatch,
        _Connection(before=_entry(), after=None, bind_identity=UUID(ID)),
    )
    resolved: list[SecretRef] = []

    async def resolver(ref: SecretRef) -> Secret:
        resolved.append(ref)
        return Secret("bind-secret")

    context = ActionContext(secret_resolver=resolver)
    source_config = _config()
    with pytest.raises(ResourceError, match="conflict") as failure:
        await user_rename.rename_user(
            context,
            source_config,
            REF,
            "one",
            {"name": "renamed"},
        )
    assert failure.value.effect == "not_applied"
    assert resolved == [_config().bind_password_ref]
    assert not conn.modify_dn_calls


_NO_READBACK_SEARCHES = 3


@pytest.mark.parametrize("code", [68, 66])
def test_explicit_modifydn_refusal_is_conflict_without_readback(
    monkeypatch: pytest.MonkeyPatch, code: int
) -> None:
    conn = _native(
        monkeypatch,
        _Connection(before=_entry(), after=None),
    )
    conn.result_code = code
    conn.acknowledged = False
    source_config = _config()
    with pytest.raises(ResourceError, match="conflict"):
        user_rename._rename_sync(source_config, "secret", REF, "one", {"name": "renamed"})
    assert len(conn.modify_dn_calls) == 1
    # RootDSE, target observation and bind identity only: no readback search.
    assert len(conn.search_calls) == _NO_READBACK_SEARCHES
    assert conn.unbound


@pytest.mark.asyncio
async def test_registered_action_refuses_bind_target_as_pre_effect_conflict(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(
        monkeypatch,
        _Connection(before=_entry(), after=None, bind_identity=UUID(ID)),
    )
    spec = find_action("directory.rename_user_managed")
    context = ActionContext(secret_resolver=AsyncMock(return_value=Secret("bind-secret")))
    payload = {
        "request": _request().model_dump(mode="json"),
        "config": _config().model_dump(mode="json"),
    }
    with pytest.raises(ResourceError, match="conflict") as failure:
        await spec.invoke(context, payload)
    assert failure.value.effect == "not_applied"
    assert not conn.modify_dn_calls


def test_unsupported_assertion_refuses_before_effect(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _native(
        monkeypatch,
        _Connection(before=_entry(), after=None, supported=False),
    )
    source_config = _config()
    with pytest.raises(ResourceError, match="unsupported"):
        user_rename._rename_sync(source_config, "secret", REF, "one", {"name": "renamed"})
    assert not conn.modify_dn_calls


def test_lost_ack_is_unknown_and_not_retried(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _native(
        monkeypatch,
        _Connection(
            before=_entry(),
            after=_entry(dn="uid=renamed,dc=example,dc=com", revision="two", uid="renamed"),
        ),
    )
    conn.acknowledged = False
    source_config = _config()
    with pytest.raises(ResourceError, match="effect_unknown"):
        user_rename._rename_sync(source_config, "secret", REF, "one", {"name": "renamed"})
    assert len(conn.modify_dn_calls) == 1
    assert conn.unbound


def test_readback_of_another_identity_is_unknown(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _native(
        monkeypatch,
        _Connection(
            before=_entry(),
            after=_entry(
                dn="uid=renamed,dc=example,dc=com",
                revision="two",
                uid="renamed",
                identity=OTHER_ID,
            ),
        ),
    )
    source_config = _config()
    with pytest.raises(ResourceError, match="effect_unknown"):
        user_rename._rename_sync(source_config, "secret", REF, "one", {"name": "renamed"})
    assert len(conn.modify_dn_calls) == 1


def test_unchanged_name_returns_the_same_identity_without_modifydn(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(monkeypatch, _Connection(before=_entry(uid="user"), after=None))
    result, changed = user_rename._rename_sync(_config(), "secret", REF, "one", {"name": "user"})
    assert result.ref == REF
    assert result.version == "one"
    assert not changed
    assert not conn.modify_dn_calls


def test_ad_and_disabled_sources_refuse_before_secret() -> None:
    ad_config = _config(dialect="active_directory")
    with pytest.raises(ResourceError, match="unsupported"):
        user_rename._rename_value(ad_config, REF, "one", {"name": "x"})
    disabled_config = _config(enabled=False)
    with pytest.raises(ResourceError, match="permission_denied"):
        user_rename._rename_value(disabled_config, REF, "one", {"name": "x"})
    source_config = _config()
    with pytest.raises(ResourceError, match="invalid_request"):
        user_rename._rename_value(source_config, REF, "one", {"name": "not a login"})
