"""Managed credential set/reset: preflight, atomic modify, unknown without retry."""

from __future__ import annotations

from datetime import UTC, datetime
from unittest.mock import AsyncMock
from uuid import UUID

import pytest
from ldap3.core.exceptions import LDAPInvalidCredentialsResult, LDAPResponseTimeoutError
from ldap_managed_fake import (
    AD_DSA,
    ID,
    Connection,
    ad_entry,
    ad_version,
    config,
    openldap_entry,
)
from urm_directory_ldap import plugin, user_credentials
from urm_directory_ldap.plugin import LdapConfig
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
    build_resource_plan,
    validate_operation,
)

REF = ResourceRef(source_id=UUID(int=1), resource_type="user", external_id=ID)
OTHER_ID = "6f1c2b3a-4d5e-4f60-8192-a3b4c5d6e7f8"
NEW_SECRET = "secret://new-password"
URI = SecretRef(NEW_SECRET)


def _preflight(before: dict[str, object] | None = None, *, supported: bool = True) -> Connection:
    return Connection(
        before=before or openldap_entry(),
        after=None,
        mechanism_name="unused",
        mechanism_before=[],
        supported=supported,
    )


def _apply(
    before: dict[str, object] | None = None, after: dict[str, object] | None = None
) -> Connection:
    return Connection(
        before=before or openldap_entry(),
        after=after or openldap_entry(revision="two"),
        mechanism_name="unused",
        mechanism_before=[],
        mechanism_after=[],
    )


def _factory(monkeypatch: pytest.MonkeyPatch, connections: list[Connection]) -> list[Connection]:
    queue = iter(connections)
    monkeypatch.setattr(user_credentials, "_connect", lambda *_args: next(queue))
    return connections


class _Secrets:
    def __init__(self, *, bind: str = "bind-secret", new: str = "new-secret") -> None:
        self.refs: list[SecretRef] = []
        self._bind = bind
        self._new = new

    async def __call__(self, ref: SecretRef) -> Secret:
        self.refs.append(ref)
        if ref == config().bind_password_ref:
            return Secret(self._bind)
        if ref == URI:
            return Secret(self._new)
        raise AssertionError(ref)


async def _run(
    secrets: _Secrets,
    *,
    version: str = "one",
    source: LdapConfig | None = None,
) -> tuple[ResourceObject, tuple[str, ...]]:
    return await user_credentials.set_password(
        ActionContext(secret_resolver=secrets),
        source or config(),
        REF,
        version,
        {"password": NEW_SECRET},
    )


@pytest.mark.asyncio
async def test_openldap_password_replace_is_assertion_guarded(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    preflight = _preflight()
    apply = _apply()
    _factory(monkeypatch, [preflight, apply])
    secrets = _Secrets()
    result, changed = await _run(secrets)
    assert changed == ("password",)
    assert result.ref == REF
    assert result.version == "two"
    assert secrets.refs == [config().bind_password_ref, URI]
    call = apply.modify_calls[0]
    change = next(iter(call["changes"].values()))[0]
    assert change[1] == ["new-secret"]
    control = call["controls"][0]
    assert str(control["controlType"]) == "1.3.6.1.1.12"
    assert bool(control["criticality"])
    assert preflight.unbound
    assert apply.unbound


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("before", "supported", "expected"),
    [
        (openldap_entry(revision="two"), True, "conflict"),
        (openldap_entry(identity=OTHER_ID), True, "conflict"),
        (openldap_entry(), False, "unsupported"),
    ],
)
async def test_refusal_happens_before_the_new_secret(
    monkeypatch: pytest.MonkeyPatch,
    before: dict[str, object],
    supported: bool,
    expected: str,
) -> None:
    _factory(monkeypatch, [_preflight(before, supported=supported)])
    secrets = _Secrets()
    with pytest.raises(ResourceError, match=expected):
        await _run(secrets)
    assert secrets.refs == [config().bind_password_ref]


@pytest.mark.asyncio
async def test_lost_ack_is_unknown_and_not_retried(monkeypatch: pytest.MonkeyPatch) -> None:
    apply = _apply()
    apply.acknowledged = False
    _factory(monkeypatch, [_preflight(), apply])
    secrets = _Secrets()
    with pytest.raises(ResourceError, match="effect_unknown"):
        await _run(secrets)
    assert len(apply.modify_calls) == 1
    assert apply.unbound


@pytest.mark.asyncio
async def test_readback_of_another_identity_is_unknown(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _factory(
        monkeypatch,
        [
            _preflight(),
            _apply(after=openldap_entry(revision="two", identity=OTHER_ID)),
        ],
    )
    secrets = _Secrets()
    with pytest.raises(ResourceError, match="effect_unknown"):
        await _run(secrets)


@pytest.mark.asyncio
async def test_ad_credential_refuses_before_secret_and_io(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    connect = AsyncMock(side_effect=AssertionError("io"))
    monkeypatch.setattr(user_credentials, "_connect", connect)
    secrets = _Secrets()
    version = ad_version("1")
    source_config = config("active_directory")
    with pytest.raises(ResourceError, match="unsupported"):
        await _run(secrets, version=version, source=source_config)
    assert secrets.refs == []
    connect.assert_not_called()


@pytest.mark.parametrize(
    "values",
    [
        {"password": "plain"},
        {"password": NEW_SECRET, "enabled": True},
        {"enabled": True},
    ],
)
def test_credential_values_require_one_unresolved_secret(values: dict[str, object]) -> None:
    ldap_config = config()
    with pytest.raises(ResourceError, match="invalid_request"):
        user_credentials.validate_credential(ldap_config, REF, "one", values)


def _operation_request(operation: str, values: dict[str, object]) -> ResourceOperationRequest:
    return ResourceOperationRequest.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": operation,
            "required_guarantee": "backend_atomic",
            "values": values,
            "preconditions": {"version": "one"},
        }
    )


def test_descriptor_declares_the_secret_and_security_channels() -> None:
    user = next(item for item in RESOURCE_SPEC.types if item.name == "user")
    operations = {item.name: item for item in user.operations}
    reset = operations["reset_password"]
    assert reset.action == "directory.reset_password_managed"
    assert reset.attributes == ()
    assert reset.secret_attributes == ("password",)
    assert reset.security_attributes == ()
    assert reset.destination == "none"
    for name, attribute in (("disable", "enabled"), ("enable", "enabled"), ("unlock", "locked")):
        operation = operations[name]
        assert operation.attributes == ()
        assert operation.secret_attributes == ()
        assert operation.security_attributes == (attribute,)
        assert operation.destination == "none"
    attributes = {item.name: item for item in user.attributes}
    assert attributes["password"].mutation_class == "protected"
    assert attributes["password"].visibility == "secret"
    for name in ("enabled", "locked"):
        assert attributes[name].mutation_class == "security"
        assert attributes[name].visibility == "public"
        assert attributes[name].mutable


def test_secret_and_security_channels_accept_only_their_value_forms() -> None:
    validate_operation(
        RESOURCE_SPEC, _operation_request("reset_password", {"password": NEW_SECRET})
    )
    plain_request = _operation_request("reset_password", {"password": "plain"})
    with pytest.raises(ResourceError, match="invalid_secret"):
        validate_operation(RESOURCE_SPEC, plain_request)
    validate_operation(RESOURCE_SPEC, _operation_request("disable", {"enabled": False}))
    secret_request = _operation_request("disable", {"enabled": NEW_SECRET})
    with pytest.raises(ResourceError, match="invalid_request"):
        validate_operation(RESOURCE_SPEC, secret_request)


@pytest.mark.asyncio
async def test_registered_credential_action_dispatches_the_typed_request(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    observation = ResourceObject(
        ref=REF,
        attributes={"id": ID, "dn": "uid=user,dc=example,dc=com"},
        redacted_fields=("password",),
        version="two",
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )
    native = AsyncMock(return_value=(observation, ("password",)))
    monkeypatch.setattr(user_credentials, "set_password", native)
    spec = find_action("directory.reset_password_managed")
    result = await spec.invoke(
        ActionContext(secret_resolver=AsyncMock()),
        {
            "request": _operation_request("reset_password", {"password": NEW_SECRET}).model_dump(
                mode="json"
            ),
            "config": config().model_dump(mode="json"),
        },
    )
    assert isinstance(result, ResourceOperationResult)
    assert result.status == "applied"
    assert result.changed_attributes == ("password",)
    await_args = native.await_args
    assert await_args is not None
    assert await_args.args[2] == REF
    assert await_args.args[3] == "one"


def test_credential_is_advertised_only_for_writable_openldap() -> None:
    openldap = observed_resource(
        openldap_entry(),
        config(),
        UUID(int=1),
        "user",
        datetime.now(UTC),
        policy_enforced=True,
    )
    assert "reset_password" in openldap.supported_operations
    disabled = observed_resource(
        openldap_entry(),
        config(enabled=False),
        UUID(int=1),
        "user",
        datetime.now(UTC),
        policy_enforced=True,
    )
    assert "reset_password" not in disabled.supported_operations
    active_directory = observed_resource(
        ad_entry(),
        config("active_directory"),
        UUID(int=1),
        "user",
        datetime.now(UTC),
        context=AD_DSA,
    )
    assert "reset_password" not in active_directory.supported_operations


def test_registered_action_is_typed_for_the_loader() -> None:
    spec = find_action("directory.reset_password_managed")
    assert spec.inputs is plugin.LdapCredentialInput
    assert spec.outputs is ResourceOperationResult


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("failure", "expected"),
    [
        (LDAPResponseTimeoutError("lost"), "timeout"),
        (LDAPInvalidCredentialsResult(result=49, message="bad"), "invalid_secret"),
        (OSError("network"), "unavailable"),
    ],
)
async def test_preflight_failure_stays_in_its_own_stage(
    monkeypatch: pytest.MonkeyPatch, failure: Exception, expected: str
) -> None:
    def connect(*_args: object) -> object:
        raise failure

    monkeypatch.setattr(user_credentials, "_connect", connect)
    secrets = _Secrets()
    with pytest.raises(ResourceError, match=expected):
        await _run(secrets)
    assert secrets.refs == [config().bind_password_ref]


@pytest.mark.asyncio
async def test_new_secret_resolution_failure_is_invalid_secret(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _factory(monkeypatch, [_preflight()])

    class _BrokenSecrets(_Secrets):
        async def __call__(self, ref: SecretRef) -> Secret:
            if ref == URI:
                raise RuntimeError("secret store")
            return await super().__call__(ref)

    broken_secrets = _BrokenSecrets()
    with pytest.raises(ResourceError, match="invalid_secret"):
        await _run(broken_secrets)


@pytest.mark.asyncio
async def test_constraint_violation_rejects_the_password_without_effect(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    apply = _apply()
    apply.modify_code = 19
    apply.acknowledged = False
    _factory(monkeypatch, [_preflight(), apply])
    secrets = _Secrets()
    with pytest.raises(ResourceError, match="conflict"):
        await _run(secrets)
    assert len(apply.modify_calls) == 1
    assert apply.unbound


def test_credential_plan_redacts_the_secret_value() -> None:
    observation = ResourceObject(
        ref=REF,
        attributes={"id": ID, "dn": "uid=user,dc=example,dc=com"},
        version="one",
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
        supported_operations=("reset_password",),
    )
    plan = build_resource_plan(
        RESOURCE_SPEC,
        _operation_request("reset_password", {"password": NEW_SECRET}),
        observation,
    )
    assert plan.allowed_attributes == ("password",)
    assert len(plan.changes) == 1
    change = plan.changes[0]
    assert change.attribute == "password"
    assert change.redacted is True
    assert change.before is None
    assert change.after is None
    assert NEW_SECRET not in plan.model_dump_json()
