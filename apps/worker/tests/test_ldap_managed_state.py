"""Managed account state: atomic enable/disable/unlock with UUID readback."""

from __future__ import annotations

from datetime import UTC, datetime
from unittest.mock import AsyncMock, MagicMock
from uuid import UUID

import ldap3
import pytest
from ldap_managed_fake import (
    AD_DSA,
    ID,
    POLICY_DN,
    Connection,
    ad_entry,
    ad_version,
    config,
    openldap_entry,
)
from urm_directory_ldap import user_state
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
)

REF = ResourceRef(source_id=UUID(int=1), resource_type="user", external_id=ID)
OTHER_ID = "6f1c2b3a-4d5e-4f60-8192-a3b4c5d6e7f8"


def _native(monkeypatch: pytest.MonkeyPatch, conn: Connection) -> Connection:
    monkeypatch.setattr(user_state, "_connect", lambda *_args: conn)
    return conn


def _openldap(  # noqa: PLR0913 - explicit fixture knobs for each policy scenario
    *,
    before_locked: bool = False,
    after_locked: bool = True,
    supported: bool = True,
    bind_identity: str = str(UUID(int=999)),
    before: dict[str, object] | None = None,
    policy_subentry: str | None = POLICY_DN,
    pwd_lockout: object | None = "TRUE",
    policy_read_failure: bool = False,
) -> Connection:
    return Connection(
        before=before or openldap_entry(),
        after=openldap_entry(revision="two", locked=after_locked),
        mechanism_name="pwdAccountLockedTime",
        mechanism_before=["000001010000Z"] if before_locked else [],
        mechanism_after=["000001010000Z"] if after_locked else [],
        supported=supported,
        bind_identity=bind_identity,
        policy_subentry=policy_subentry,
        pwd_lockout=pwd_lockout,
        policy_read_failure=policy_read_failure,
    )


def test_openldap_disable_replaces_the_mechanism_attribute(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(monkeypatch, _openldap())
    result, changed = user_state._apply_sync(
        config(), "secret", REF, "one", "disable", {"enabled": False}
    )
    assert changed == ("enabled",)
    assert result.ref == REF
    assert result.version == "two"
    call = conn.modify_calls[0]
    assert call["changes"] == {"pwdAccountLockedTime": [(ldap3.MODIFY_REPLACE, ["000001010000Z"])]}
    control = call["controls"][0]
    assert str(control["controlType"]) == "1.3.6.1.1.12"
    assert bool(control["criticality"])
    assert b"entryUUID" in bytes(control["controlValue"])
    assert conn.unbound


def test_openldap_enable_and_unlock_delete_the_mechanism_attribute(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    for operation in ("enable", "unlock"):
        conn = _native(
            monkeypatch,
            Connection(
                before=openldap_entry(locked=True),
                after=openldap_entry(revision="two"),
                mechanism_name="pwdAccountLockedTime",
                mechanism_before=["000001010000Z"],
                mechanism_after=[],
            ),
        )
        _, changed = user_state._apply_sync(
            config(),
            "secret",
            REF,
            "one",
            operation,
            {"enabled": True} if operation == "enable" else {"locked": False},
        )
        assert changed == ("enabled" if operation == "enable" else "locked",)
        assert conn.modify_calls[0]["changes"] == {
            "pwdAccountLockedTime": [(ldap3.MODIFY_DELETE, [])]
        }


def test_openldap_disable_of_an_already_disabled_account_is_unchanged(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(
        monkeypatch,
        Connection(
            before=openldap_entry(locked=True),
            after=None,
            mechanism_name="pwdAccountLockedTime",
            mechanism_before=["000001010000Z"],
        ),
    )
    result, changed = user_state._apply_sync(
        config(), "secret", REF, "one", "disable", {"enabled": False}
    )
    assert result.ref == REF
    assert not changed
    assert not conn.modify_calls


def test_stale_version_and_wrong_identity_refuse_before_effect(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stale = _native(
        monkeypatch,
        Connection(
            before=openldap_entry(revision="two"),
            after=None,
            mechanism_name="pwdAccountLockedTime",
            mechanism_before=[],
        ),
    )
    ldap_config = config()
    with pytest.raises(ResourceError, match="conflict"):
        user_state._apply_sync(ldap_config, "secret", REF, "one", "disable", {"enabled": False})
    assert not stale.modify_calls
    wrong = _native(
        monkeypatch,
        Connection(
            before=openldap_entry(identity=OTHER_ID),
            after=None,
            mechanism_name="pwdAccountLockedTime",
            mechanism_before=[],
        ),
    )
    with pytest.raises(ResourceError, match="conflict"):
        user_state._apply_sync(ldap_config, "secret", REF, "one", "disable", {"enabled": False})
    assert not wrong.modify_calls


def test_unsupported_assertion_and_bind_identity_refuse_before_effect(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    unsupported = _native(monkeypatch, _openldap(supported=False))
    ldap_config = config()
    with pytest.raises(ResourceError, match="unsupported"):
        user_state._apply_sync(ldap_config, "secret", REF, "one", "disable", {"enabled": False})
    assert not unsupported.modify_calls
    protected = _native(monkeypatch, _openldap(bind_identity=ID))
    with pytest.raises(ResourceError, match="conflict") as failure:
        user_state._apply_sync(ldap_config, "secret", REF, "one", "disable", {"enabled": False})
    assert failure.value.effect == "not_applied"
    assert not protected.modify_calls


def test_lost_ack_is_unknown_and_not_retried(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = _native(monkeypatch, _openldap())
    conn.acknowledged = False
    ldap_config = config()
    with pytest.raises(ResourceError, match="effect_unknown"):
        user_state._apply_sync(ldap_config, "secret", REF, "one", "disable", {"enabled": False})
    assert len(conn.modify_calls) == 1
    assert conn.unbound


@pytest.mark.asyncio
async def test_ad_state_refuses_before_secret_and_io(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    resolver = AsyncMock(side_effect=AssertionError("secret"))
    connect = AsyncMock(side_effect=AssertionError("io"))
    monkeypatch.setattr(user_state, "_connect", connect)
    context = ActionContext(secret_resolver=resolver)
    ad_config = config("active_directory")
    version = ad_version("1")
    with pytest.raises(ResourceError, match="unsupported"):
        await user_state.apply_state(
            context,
            ad_config,
            REF,
            version,
            "disable",
            {"enabled": False},
        )
    resolver.assert_not_called()
    connect.assert_not_called()


@pytest.mark.asyncio
async def test_action_refuses_disabled_source_before_secret() -> None:
    resolver = AsyncMock(side_effect=AssertionError("secret"))
    context = ActionContext(secret_resolver=resolver)
    disabled_config = config(enabled=False)
    with pytest.raises(ResourceError, match="permission_denied"):
        await user_state.apply_state(
            context,
            disabled_config,
            REF,
            "one",
            "disable",
            {"enabled": False},
        )
    resolver.assert_not_called()


@pytest.mark.asyncio
async def test_action_resolves_only_the_bind_secret(monkeypatch: pytest.MonkeyPatch) -> None:
    _native(monkeypatch, _openldap())
    resolved: list[object] = []

    async def resolver(ref: SecretRef) -> Secret:
        resolved.append(ref)
        return Secret("bind-secret")

    _, changed = await user_state.apply_state(
        ActionContext(secret_resolver=resolver),
        config(),
        REF,
        "one",
        "disable",
        {"enabled": False},
    )
    assert changed == ("enabled",)
    assert resolved == [config().bind_password_ref]


def _request(operation: str, values: dict[str, object]) -> ResourceOperationRequest:
    return ResourceOperationRequest.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": operation,
            "required_guarantee": "backend_atomic",
            "values": values,
            "preconditions": {"version": "one"},
        }
    )


def test_real_loader_registers_the_three_typed_state_actions() -> None:
    from urm_directory_ldap import plugin  # noqa: PLC0415 - loader owns initialization

    for name in (
        "directory.disable_user_managed",
        "directory.enable_user_managed",
        "directory.unlock_user_managed",
    ):
        spec = find_action(name)
        assert spec.inputs is plugin.LdapStateInput
        assert spec.outputs is ResourceOperationResult
        assert spec.inputs.model_fields["config"].annotation is plugin.LdapConfig
        assert not spec.form_check


@pytest.mark.asyncio
async def test_registered_state_action_dispatches_through_native_owner(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    observation = ResourceObject(
        ref=REF,
        attributes={"id": ID, "dn": "uid=user,dc=example,dc=com", "enabled": False},
        version="two",
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )
    native = AsyncMock(return_value=(observation, ("enabled",)))
    monkeypatch.setattr(user_state, "apply_state", native)
    spec = find_action("directory.disable_user_managed")
    result = await spec.invoke(
        ActionContext(secret_resolver=AsyncMock()),
        {
            "request": _request("disable", {"enabled": False}).model_dump(mode="json"),
            "config": config().model_dump(mode="json"),
        },
    )
    assert isinstance(result, ResourceOperationResult)
    assert result.status == "applied"
    assert result.changed_attributes == ("enabled",)
    assert result.resource is observation
    await_args = native.await_args
    assert await_args is not None
    assert await_args.args[2] == REF
    assert await_args.args[4] == "disable"


@pytest.mark.parametrize("lockout", [True, "TRUE", "true"])
def test_proved_lockout_allows_the_state_modify(
    monkeypatch: pytest.MonkeyPatch, lockout: object
) -> None:
    conn = _native(monkeypatch, _openldap(pwd_lockout=lockout))
    result, changed = user_state._apply_sync(
        config(), "secret", REF, "one", "disable", {"enabled": False}
    )
    assert changed == ("enabled",)
    assert result.attributes["enabled"] is False
    assert len(conn.modify_calls) == 1


@pytest.mark.parametrize(
    ("policy_subentry", "pwd_lockout", "policy_read_failure"),
    [
        (None, "TRUE", False),
        (POLICY_DN, "FALSE", False),
        (POLICY_DN, None, False),
        (POLICY_DN, True, True),
        (POLICY_DN, False, False),
        (POLICY_DN, 1, False),
        (POLICY_DN, "1", False),
        (POLICY_DN, "yes", False),
        (POLICY_DN, [True, True], False),
        (POLICY_DN, "TRUE", True),
    ],
)
def test_unproved_policy_refuses_before_modify(
    monkeypatch: pytest.MonkeyPatch,
    policy_subentry: str | None,
    pwd_lockout: object | None,
    policy_read_failure: bool,
) -> None:
    conn = _native(
        monkeypatch,
        _openldap(
            policy_subentry=policy_subentry,
            pwd_lockout=pwd_lockout,
            policy_read_failure=policy_read_failure,
        ),
    )
    ldap_config = config()
    with pytest.raises(ResourceError, match="unsupported") as failure:
        user_state._apply_sync(ldap_config, "secret", REF, "one", "disable", {"enabled": False})
    assert failure.value.effect == "not_applied"
    assert not conn.modify_calls


def test_state_operations_are_advertised_only_for_openldap() -> None:
    openldap = observed_resource(
        openldap_entry(),
        config(),
        UUID(int=1),
        "user",
        datetime.now(UTC),
        policy_enforced=True,
    )
    assert openldap.supported_operations == (
        "rename",
        "disable",
        "enable",
        "unlock",
        "reset_password",
        "delete",
        "move",
    )
    assert openldap.attributes["enabled"] is True
    assert openldap.attributes["locked"] is False
    for enforced in (False, None):
        unproved = observed_resource(
            openldap_entry(),
            config(),
            UUID(int=1),
            "user",
            datetime.now(UTC),
            policy_enforced=enforced,
        )
        assert "disable" not in unproved.supported_operations
        assert "enable" not in unproved.supported_operations
        assert "unlock" not in unproved.supported_operations
        assert "reset_password" in unproved.supported_operations
        assert "enabled" not in unproved.attributes
        assert "locked" not in unproved.attributes
        assert "enabled" in unproved.unavailable_fields
        assert "locked" in unproved.unavailable_fields
    active_directory = observed_resource(
        ad_entry(),
        config("active_directory"),
        UUID(int=1),
        "user",
        datetime.now(UTC),
        context=AD_DSA,
    )
    assert "disable" not in active_directory.supported_operations
    assert "enable" not in active_directory.supported_operations
    assert "unlock" not in active_directory.supported_operations
    assert "reset_password" not in active_directory.supported_operations


def test_state_plan_uses_the_visible_security_channel() -> None:
    observation = observed_resource(
        openldap_entry(),
        config(),
        UUID(int=1),
        "user",
        datetime.now(UTC),
        policy_enforced=True,
    )
    plan = build_resource_plan(
        RESOURCE_SPEC,
        _request("disable", {"enabled": False}),
        observation,
    )
    assert plan.allowed_attributes == ("enabled",)
    assert plan.changes[0].attribute == "enabled"
    assert plan.changes[0].before is True
    assert plan.changes[0].after is False
    assert plan.changes[0].redacted is False


@pytest.mark.parametrize(
    "after_value",
    ["000001010000Z", b"000001010000Z", datetime(2026, 1, 1, tzinfo=UTC)],
)
def test_disable_readback_accepts_native_lockout_shapes(
    monkeypatch: pytest.MonkeyPatch, after_value: object
) -> None:
    conn = _native(
        monkeypatch,
        Connection(
            before=openldap_entry(),
            after=openldap_entry(revision="two", locked=True),
            mechanism_name="pwdAccountLockedTime",
            mechanism_before=[],
            mechanism_after=[after_value],
        ),
    )
    result, changed = user_state._apply_sync(
        config(), "secret", REF, "one", "disable", {"enabled": False}
    )
    assert changed == ("enabled",)
    assert result.attributes["enabled"] is False
    assert result.attributes["locked"] is True
    assert len(conn.modify_calls) == 1


@pytest.mark.parametrize("values", [[""], [b""], [None], [1], [True], ["a", "b"]])
def test_malformed_lockout_refuses_before_modify(
    monkeypatch: pytest.MonkeyPatch, values: list[object]
) -> None:
    conn = _native(
        monkeypatch,
        Connection(
            before=openldap_entry(),
            after=None,
            mechanism_name="pwdAccountLockedTime",
            mechanism_before=values,
        ),
    )
    ldap_config = config()
    with pytest.raises(ResourceError, match="invalid_provider_response"):
        user_state._apply_sync(ldap_config, "secret", REF, "one", "disable", {"enabled": False})
    assert not conn.modify_calls


def test_duplicate_case_insensitive_key_refuses_before_modify(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    conn = _native(
        monkeypatch,
        Connection(
            before=openldap_entry(),
            after=None,
            mechanism_name="pwdAccountLockedTime",
            mechanism_before=["000001010000Z"],
            duplicate_mechanism=True,
        ),
    )
    ldap_config = config()
    with pytest.raises(ResourceError, match="invalid_provider_response"):
        user_state._apply_sync(ldap_config, "secret", REF, "one", "disable", {"enabled": False})
    assert not conn.modify_calls


def test_non_str_attribute_key_is_malformed(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(
        user_state,
        "_search",
        lambda *_args, **_kwargs: [
            {
                "dn": "uid=user,dc=example,dc=com",
                "attributes": {1: ["000001010000Z"]},
            }
        ],
    )
    ldap_config = config()
    connection = MagicMock()
    with pytest.raises(ResourceError, match="invalid_provider_response"):
        user_state._account_state(connection, ldap_config, "uid=user,dc=example,dc=com")


def test_credential_is_registered_and_move_is_not() -> None:
    assert (
        find_action("directory.reset_password_managed").name == "directory.reset_password_managed"
    )
    with pytest.raises(LookupError):
        find_action("directory.move_user_managed")
