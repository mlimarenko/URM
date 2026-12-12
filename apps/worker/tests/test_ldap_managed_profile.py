"""Managed profile dispatch and observed-precondition enforcement."""

from datetime import UTC, datetime
from unittest.mock import AsyncMock
from uuid import UUID

import pytest
from pydantic import ValidationError
from urm_directory_ldap import plugin, user_profile
from urm_directory_ldap.resource_read import RESOURCE_SPEC

from urm_worker.plugins import ActionContext
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceFreshness,
    ResourceObject,
    ResourceOperationRequest,
    ResourceOperationResult,
    ResourceRef,
    validate_operation,
)

ID = "550e8400-e29b-41d4-a716-446655440000"
REF = ResourceRef(source_id=UUID(int=1), resource_type="user", external_id=ID)
VERSION = f"ad1:{UUID(int=101)}:{UUID(int=102)}:1"


def config(dialect: str = "active_directory", *, enabled: bool = True) -> plugin.LdapConfig:
    return plugin.LdapConfig.model_validate(
        {
            "dialect": dialect,
            "mode": "ldaps",
            "hosts": ["unused"],
            "base_dn": "dc=example,dc=com",
            "bind_dn": "cn=service,dc=example,dc=com",
            "bind_password_ref": "unused",
            "allow_writes": enabled,
        }
    )


def request(
    *, observed: bool = True, field: str = "description", expectation: object = None
) -> ResourceOperationRequest:
    return ResourceOperationRequest.model_validate(
        {
            "target": {"kind": "object", "ref": REF.model_dump(mode="json")},
            "operation": "update_profile_observed" if observed else "update_profile",
            "required_guarantee": "observed_precondition" if observed else "backend_atomic",
            "values": {field: ["after"]},
            "preconditions": {
                "version": VERSION if observed else "one",
                "expectations": {field: expectation or {"kind": "present", "value": ["before"]}}
                if observed
                else {},
            },
        }
    )


def observation(*, hidden: bool = False, value: str = "before") -> ResourceObject:
    return ResourceObject(
        ref=REF,
        attributes={"id": ID, "dn": "uid=user,dc=example,dc=com", "description": [value]},
        redacted_fields=("description",) if hidden else (),
        version=VERSION,
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )


@pytest.mark.parametrize(
    "field",
    [
        "id",
        "dn",
        "login_names",
        "user_account_control",
        "member",
        "userPassword",
        "2.5.4.35",
        "mail;lang-en",
    ],
)
def test_protected_and_raw_fields_refused(field: str) -> None:
    with pytest.raises((ResourceError, ValidationError)):
        _validate_refused_field(field)


def _validate_refused_field(field: str) -> None:
    """A protected or raw field is refused either while building the request or by the operation."""
    validate_operation(RESOURCE_SPEC, request(field=field))


@pytest.mark.asyncio
async def test_wrong_guarantee_and_missing_expectations_refused_before_effect() -> None:
    resolver = AsyncMock(side_effect=AssertionError("secret"))
    ctx = ActionContext(secret_resolver=resolver)
    wrong = request().model_copy(update={"required_guarantee": "backend_atomic"})
    for bad in (
        wrong,
        request().model_copy(
            update={
                "preconditions": request().preconditions.model_copy(update={"expectations": {}})
            }
        ),
    ):
        profile_input = plugin.LdapProfileInput(config=config(), request=bad)
        with pytest.raises(ResourceError, match="invalid_request"):
            await plugin.update_profile_observed(ctx, profile_input)
    resolver.assert_not_called()


@pytest.mark.asyncio
@pytest.mark.parametrize("changed", [(), ("description",)])
async def test_native_result_propagated(
    monkeypatch: pytest.MonkeyPatch, changed: tuple[str, ...]
) -> None:
    native = AsyncMock(return_value=(observation(), changed))
    monkeypatch.setattr(user_profile, "write_profile_observed", native)
    ctx = ActionContext(secret_resolver=AsyncMock())
    result = await plugin.update_profile_observed(
        ctx, plugin.LdapProfileInput(config=config(), request=request())
    )
    assert isinstance(result, ResourceOperationResult)
    assert result.status == ("applied" if changed else "unchanged")
    assert result.changed_attributes == changed
    assert result.resource is native.return_value[0]
    assert native.await_args is not None
    assert native.await_args.kwargs["request"] == request()


@pytest.mark.parametrize("hidden", [False, True])
def test_observed_expectation_checked_on_bound_connection_before_modify(
    monkeypatch: pytest.MonkeyPatch, hidden: bool
) -> None:
    from test_plugin_directory_resource_writes import (  # noqa: PLC0415 - share native connection fixture
        ad_entry,
        connection,
    )

    conn = connection(monkeypatch, [ad_entry()])
    monkeypatch.setattr(
        user_profile, "_ad_context", lambda _conn: (str(UUID(int=101)), str(UUID(int=102)))
    )
    if hidden:
        monkeypatch.setattr(user_profile, "_observe", lambda *_args: observation(hidden=True))
    expected = request(expectation={"kind": "present", "value": ["different"]})
    ldap_config = config()
    with pytest.raises(ResourceError, match="conflict"):
        user_profile._write_sync(
            ldap_config,
            "synthetic",
            REF,
            VERSION,
            {"description": ["after"]},
            mode="observed",
            request=expected,
        )
    conn.modify.assert_not_called()


def test_observed_noop_with_matching_expectation_does_not_modify(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from test_plugin_directory_resource_writes import (  # noqa: PLC0415 - share native connection fixture
        ad_entry,
        connection,
    )

    conn = connection(monkeypatch, [ad_entry(description="after")])
    monkeypatch.setattr(
        user_profile, "_ad_context", lambda _conn: (str(UUID(int=101)), str(UUID(int=102)))
    )
    matching = request(expectation={"kind": "present", "value": ["after"]})
    result, changed = user_profile._write_sync(
        config(),
        "synthetic",
        REF,
        VERSION,
        {"description": ["after"]},
        mode="observed",
        request=matching,
    )
    assert result.ref == REF
    assert changed == ()
    conn.modify.assert_not_called()


@pytest.mark.asyncio
async def test_disabled_and_wrong_dialect_refuse_before_secret() -> None:
    resolver = AsyncMock(side_effect=AssertionError("secret"))
    ctx = ActionContext(secret_resolver=resolver)
    disabled_input = plugin.LdapProfileInput(config=config(enabled=False), request=request())
    with pytest.raises(ResourceError, match="permission_denied"):
        await plugin.update_profile_observed(ctx, disabled_input)
    unobserved_input = plugin.LdapProfileInput(config=config(), request=request(observed=False))
    with pytest.raises(ResourceError, match="unsupported"):
        await plugin.update_profile(ctx, unobserved_input)
    resolver.assert_not_called()


@pytest.mark.asyncio
async def test_native_backend_failure_is_sanitized(monkeypatch: pytest.MonkeyPatch) -> None:
    def fail(*_args: object, **_kwargs: object) -> None:
        raise RuntimeError("backend-private-password-canary")

    monkeypatch.setattr(user_profile, "_write_sync", fail)
    from pydantic import SecretStr  # noqa: PLC0415 - test secret remains local

    ctx = ActionContext(secret_resolver=AsyncMock(return_value=SecretStr("secret-canary")))
    failing_input = plugin.LdapProfileInput(config=config(), request=request())
    with pytest.raises(ResourceError, match="unavailable") as raised:
        await plugin.update_profile_observed(ctx, failing_input)
    assert "canary" not in str(raised.value)
    assert raised.value.__suppress_context__


def test_clear_present_string_list_accepts_absent_after_readback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import ldap3  # noqa: PLC0415 - a test-local constant from the provider dependency

    class Connection:
        strategy_type = ldap3.SYNC
        bound = True
        auto_referrals = False

        def __init__(self) -> None:
            self.result = {"result": 0}

        def modify(self, _dn: str, _changes: object, controls: object = None) -> bool:
            assert controls is not None
            return True

        def unbind(self) -> None:
            return None

    before = observation(value="before")
    after = ResourceObject(
        ref=REF,
        attributes={"id": ID, "dn": "uid=user,dc=example,dc=com"},
        unavailable_fields=("description",),
        version="20261107120807.359799Z#000000#000#000000",
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )
    reads = iter([before, after])
    monkeypatch.setattr(user_profile, "_connect", lambda *_args, **_kwargs: Connection())
    monkeypatch.setattr(user_profile, "_observe", lambda *_args, **_kwargs: next(reads))

    result, changed = user_profile._write_sync(
        config("openldap"),
        "secret",
        REF,
        VERSION,
        {"description": []},
    )
    assert changed == ("description",)
    assert result.attributes["id"] == ID
