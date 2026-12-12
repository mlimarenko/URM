"""Native profile writes use an immutable identity and conditional modify."""

from typing import Any
from unittest.mock import AsyncMock, MagicMock
from uuid import UUID

import ldap3
import pytest
from ldap3.core.exceptions import LDAPInsufficientAccessRightsResult, LDAPInvalidCredentialsResult
from pydantic import SecretStr
from urm_directory_ldap import resource_read, user_profile
from urm_directory_ldap.identity import decode_identity
from urm_directory_ldap.plugin import LdapConfig

from urm_worker.plugins import SecretRef
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceGetRequest,
    ResourceObject,
    ResourceRef,
)

ID = "550e8400-e29b-41d4-a716-446655440000"
AD_DSA = (str(UUID(int=101)), str(UUID(int=102)))
REF = ResourceRef(source_id=UUID(int=1), resource_type="user", external_id=ID)


def ad_version(usn: str) -> str:
    return f"ad1:{AD_DSA[0]}:{AD_DSA[1]}:{usn}"


@pytest.fixture
def ad_context(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(user_profile, "_ad_context", lambda _conn: AD_DSA)


def source(user_filter: str | None = None) -> LdapConfig:
    return LdapConfig(
        dialect="openldap",
        mode="ldaps",
        hosts=["unused"],
        base_dn="dc=example,dc=com",
        bind_dn="cn=service,dc=example,dc=com",
        bind_password_ref=SecretRef("unused"),
        allow_writes=True,
        user_filter=user_filter,
    )


def entry(revision: str = "one", description: str = "before") -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": "uid=user,dc=example,dc=com",
        "attributes": {"objectClass": ["top", "inetOrgPerson"], "description": [description]},
        "raw_attributes": {"entryUUID": [ID.encode()], "entryCSN": [revision.encode()]},
    }


def connection(monkeypatch: pytest.MonkeyPatch, records: list[dict[str, Any]]) -> MagicMock:
    conn = MagicMock(strategy_type=ldap3.SYNC, bound=True)
    queue = iter(records)

    def search(*args: object, **kwargs: object) -> bool:
        del args, kwargs
        conn.response = [next(queue)]
        conn.result = {"result": 0}
        return True

    conn.search.side_effect = search
    conn.modify.return_value = True
    monkeypatch.setattr(user_profile, "_connect", lambda *_args: conn)
    return conn


def write(
    config: LdapConfig | None = None, version: str = "one"
) -> tuple[ResourceObject, tuple[str, ...]]:
    return user_profile._write_sync(
        config or source(), "secret", REF, version, {"description": ["after"]}
    )


def test_conditional_modify_and_readback(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = connection(monkeypatch, [entry(), entry("two", "after")])
    result, changed = write(source(user_filter="(departmentNumber=42)"))
    assert result.version == "two"
    assert changed == ("description",)
    assert len(conn.search.call_args_list) == len([entry(), entry()])
    conn.modify.assert_called_once()
    assert all(
        "departmentNumber=42" in call.args[1] and ID in call.args[1]
        for call in conn.search.call_args_list
    )
    control = conn.modify.call_args.kwargs["controls"][0]
    assert str(control["controlType"]) == "1.3.6.1.1.12"
    assert bool(control["criticality"])
    assert all(
        term in bytes(control["controlValue"])
        for term in (b"entryUUID", b"entryCSN", b"inetOrgPerson", b"departmentNumber")
    )
    conn.unbind.assert_called_once()
    assert conn.auto_referrals is False


@pytest.mark.parametrize(
    ("code", "expected"), [(122, "conflict"), (12, "unsupported"), (80, "effect_unknown")]
)
def test_failed_modify_no_retry(monkeypatch: pytest.MonkeyPatch, code: int, expected: str) -> None:
    conn = connection(monkeypatch, [entry()])

    def modify(*args: object, **kwargs: object) -> bool:
        del args, kwargs
        conn.result = {"result": code}
        return False

    conn.modify.side_effect = modify
    with pytest.raises(ResourceError, match=expected):
        write()
    conn.modify.assert_called_once()


def test_stale_even_when_unchanged(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = connection(monkeypatch, [entry(description="after")])
    with pytest.raises(ResourceError, match="conflict"):
        write(version="stale")
    conn.modify.assert_not_called()


def test_valid_noop_does_not_modify(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = connection(monkeypatch, [entry(description="after")])
    result, changed = write()
    assert result.version == "one"
    assert not changed
    conn.modify.assert_not_called()


def test_unavailable_clear_cannot_be_unchanged(monkeypatch: pytest.MonkeyPatch) -> None:
    row = entry()
    del row["attributes"]["description"]
    conn = connection(monkeypatch, [row])
    config = source()
    with pytest.raises(ResourceError, match="unavailable"):
        user_profile._write_sync(config, "secret", REF, "one", {"description": []})
    conn.modify.assert_not_called()
    conn.unbind.assert_called_once()


def test_clear_treats_absent_readback_as_the_proved_clear(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The server drops an emptied string_list, so an absent field proves the clear (URM-250)."""
    after = entry("two")
    del after["attributes"]["description"]
    conn = connection(monkeypatch, [entry(), after])
    config = source()
    result, changed = user_profile._write_sync(config, "secret", REF, "one", {"description": []})
    assert changed == ("description",)
    assert result.version == "two"
    assert "description" in result.unavailable_fields
    assert "description" not in result.attributes
    conn.modify.assert_called_once()
    conn.unbind.assert_called_once()


def test_readback_access_denied_after_effect_is_unknown(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = connection(monkeypatch, [entry()])
    search = conn.search.side_effect
    assert callable(search)
    conn.search.side_effect = [
        search(),
        LDAPInsufficientAccessRightsResult(result=50, message="private"),
    ]
    with pytest.raises(ResourceError, match="effect_unknown") as error:
        write()
    assert "private" not in str(error.value)
    conn.modify.assert_called_once()
    conn.unbind.assert_called_once()


def test_add_to_unavailable_field_requires_observed_value(monkeypatch: pytest.MonkeyPatch) -> None:
    before = entry()
    del before["attributes"]["description"]
    conn = connection(monkeypatch, [before, entry("two", "after")])
    _, changed = write()
    assert changed == ("description",)
    conn.modify.assert_called_once()


def test_all_profile_fields_map_to_trusted_names() -> None:
    values = {
        "description": ["x"],
        "telephone_numbers": ["x"],
        "given_names": ["x"],
        "surnames": ["x"],
        "display_names": ["x"],
        "mail_addresses": ["x"],
    }
    mapped = user_profile._validate(source(), REF, "one", values)
    assert set(mapped) == {
        "description",
        "telephoneNumber",
        "givenName",
        "sn",
        "displayName",
        "mail",
    }


def test_lost_ack_is_unknown(monkeypatch: pytest.MonkeyPatch) -> None:
    conn = connection(monkeypatch, [entry()])
    conn.modify.side_effect = OSError("sensitive backend message")
    with pytest.raises(ResourceError, match="effect_unknown") as error:
        write()
    assert "sensitive" not in str(error.value)
    conn.modify.assert_called_once()


def test_readback_checks_all_requested_values(monkeypatch: pytest.MonkeyPatch) -> None:
    before, after = entry(), entry("two", "after")
    before["attributes"]["mail"] = ["same@example.com"]
    after["attributes"]["mail"] = ["other@example.com"]
    connection(monkeypatch, [before, after])
    config = source()
    with pytest.raises(ResourceError, match="effect_unknown"):
        user_profile._write_sync(
            config,
            "secret",
            REF,
            "one",
            {"description": ["after"], "mail_addresses": ["same@example.com"]},
        )


@pytest.mark.parametrize(
    "records", [[entry(), entry("two", "wrong")], [entry(), entry("one", "after")], [entry()]]
)
def test_uncertain_readback(monkeypatch: pytest.MonkeyPatch, records: list[dict[str, Any]]) -> None:
    connection(monkeypatch, records)
    with pytest.raises(ResourceError, match="effect_unknown"):
        write()


@pytest.mark.parametrize(
    "values",
    [
        {"userPassword": ["x"]},
        {"description;binary": ["x"]},
        {"description": "x"},
        {"description": [""]},
        {},
    ],
)
def test_reject_untrusted_fields(values: dict[str, object]) -> None:
    config = source()
    with pytest.raises(ResourceError, match="invalid_request"):
        user_profile._validate(config, REF, "one", values)


@pytest.mark.parametrize(
    ("dialect", "attribute", "raw"),
    [
        ("openldap", "entryUUID", str(UUID(int=0)).encode()),
        ("active_directory", "objectGUID", UUID(int=0).bytes_le),
    ],
)
def test_nil_directory_identity_is_never_accepted(dialect: str, attribute: str, raw: bytes) -> None:
    with pytest.raises(ValueError, match="invalid LDAP identity"):
        decode_identity({attribute: [raw]}, dialect)


@pytest.mark.asyncio
async def test_nil_profile_target_is_rejected_before_secret_resolution() -> None:
    ctx = MagicMock()
    ctx.secret = AsyncMock()
    ref = ResourceRef(source_id=UUID(int=1), resource_type="user", external_id=str(UUID(int=0)))
    config = source()
    with pytest.raises(ResourceError, match="invalid_request"):
        await user_profile.write_profile(ctx, config, ref, "one", {"description": ["value"]})
    ctx.secret.assert_not_awaited()


def test_nil_get_target_is_rejected_before_connect(monkeypatch: pytest.MonkeyPatch) -> None:
    connect = MagicMock()
    monkeypatch.setattr(resource_read, "_connect", connect)
    ref = ResourceRef(source_id=UUID(int=1), resource_type="user", external_id=str(UUID(int=0)))
    config = source()
    resource_get_request = ResourceGetRequest(ref=ref)
    with pytest.raises(ResourceError, match="invalid_request"):
        resource_read._get_sync(config, "unused", resource_get_request)
    connect.assert_not_called()


@pytest.mark.asyncio
async def test_guards_before_secret() -> None:
    ctx = MagicMock()
    ctx.secret = AsyncMock()
    plain_config = source().model_copy(update={"mode": "plain"})
    with pytest.raises(ResourceError, match="permission_denied"):
        await user_profile.write_profile(ctx, plain_config, REF, "one", {"description": []})
    ctx.secret.assert_not_awaited()


def test_wrong_identity_or_class_is_not_written(monkeypatch: pytest.MonkeyPatch) -> None:
    row = entry()
    row["attributes"]["objectClass"] = ["groupOfNames"]
    conn = connection(monkeypatch, [row])
    with pytest.raises(ResourceError):
        write()
    conn.modify.assert_not_called()


def test_wrong_identity_is_not_written(monkeypatch: pytest.MonkeyPatch) -> None:
    row = entry()
    row["raw_attributes"]["entryUUID"] = [str(UUID(int=2)).encode()]
    conn = connection(monkeypatch, [row])
    with pytest.raises(ResourceError, match="identity_mismatch"):
        write()
    conn.modify.assert_not_called()


def test_ad_fails_closed_before_secret() -> None:
    config = source().model_copy(update={"dialect": "active_directory"})
    with pytest.raises(ResourceError, match="unsupported"):
        user_profile._validate(config, REF, "one", {"description": ["x"]})


def ad_entry(revision: str = "1", description: str = "before") -> dict[str, Any]:
    return {
        "type": "searchResEntry",
        "dn": "cn=user,dc=example,dc=com",
        "attributes": {"objectClass": ["top", "person", "user"], "description": [description]},
        "raw_attributes": {"objectGUID": [UUID(ID).bytes_le], "uSNChanged": [revision.encode()]},
    }


@pytest.mark.usefixtures("ad_context")
def test_observed_modify_addresses_guid_despite_dn_reuse(monkeypatch: pytest.MonkeyPatch) -> None:
    before, after = ad_entry(), ad_entry("2", "after")
    after["dn"] = "cn=renamed,dc=example,dc=com"
    conn = connection(monkeypatch, [before, after])
    config = source().model_copy(update={"dialect": "active_directory"})
    result, changed = user_profile._write_sync(
        config, "secret", REF, ad_version("1"), {"description": ["after"]}, mode="observed"
    )
    assert changed == ("description",)
    assert result.ref == REF
    assert result.attributes["dn"] == after["dn"]
    assert conn.modify.call_args.args[0] == f"<GUID={ID}>"
    assert conn.modify.call_args.kwargs["controls"] is None
    assert all("objectGUID=" in call.args[1] for call in conn.search.call_args_list)
    conn.modify.assert_called_once()
    conn.unbind.assert_called_once()


@pytest.mark.usefixtures("ad_context")
def test_observed_stale_and_lost_ack(monkeypatch: pytest.MonkeyPatch) -> None:
    config = source().model_copy(update={"dialect": "active_directory"})
    conn = connection(monkeypatch, [ad_entry()])
    version = ad_version("3")
    with pytest.raises(ResourceError, match="conflict"):
        user_profile._write_sync(
            config, "secret", REF, version, {"description": []}, mode="observed"
        )
    conn.modify.assert_not_called()
    conn = connection(monkeypatch, [ad_entry()])
    conn.modify.side_effect = OSError("secret diagnostic")
    version = ad_version("1")
    with pytest.raises(ResourceError, match="effect_unknown") as error:
        user_profile._write_sync(
            config, "secret", REF, version, {"description": []}, mode="observed"
        )
    assert "secret diagnostic" not in str(error.value)
    conn.modify.assert_called_once()


@pytest.mark.usefixtures("ad_context")
def test_observed_noop_requires_visible_value(monkeypatch: pytest.MonkeyPatch) -> None:
    config = source().model_copy(update={"dialect": "active_directory"})
    conn = connection(monkeypatch, [ad_entry(description="after")])
    result, changed = user_profile._write_sync(
        config, "secret", REF, ad_version("1"), {"description": ["after"]}, mode="observed"
    )
    assert result.version == ad_version("1")
    assert not changed
    conn.modify.assert_not_called()


@pytest.mark.usefixtures("ad_context")
def test_observed_bad_readback_is_unknown(monkeypatch: pytest.MonkeyPatch) -> None:
    config = source().model_copy(update={"dialect": "active_directory"})
    conn = connection(monkeypatch, [ad_entry(), ad_entry("2", "wrong")])
    version = ad_version("1")
    with pytest.raises(ResourceError, match="effect_unknown"):
        user_profile._write_sync(
            config, "secret", REF, version, {"description": ["after"]}, mode="observed"
        )
    conn.modify.assert_called_once()


@pytest.mark.parametrize("as_exception", [False, True])
def test_modify_permission_refusal_is_known(
    monkeypatch: pytest.MonkeyPatch, as_exception: bool
) -> None:
    conn = connection(monkeypatch, [entry()])
    if as_exception:
        conn.modify.side_effect = LDAPInsufficientAccessRightsResult(result=50, message="private")
    else:

        def refuse(*args: object, **kwargs: object) -> bool:
            del args, kwargs
            conn.result = {"result": 50, "message": "private"}
            return False

        conn.modify.side_effect = refuse
    with pytest.raises(ResourceError, match="permission_denied") as error:
        write()
    assert "private" not in str(error.value)
    conn.modify.assert_called_once()
    conn.unbind.assert_called_once()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("exc", "expected"),
    [
        (LDAPInvalidCredentialsResult(result=49, message="private"), "invalid_secret"),
        (LDAPInsufficientAccessRightsResult(result=50, message="private"), "permission_denied"),
    ],
)
async def test_read_native_errors_are_mapped_and_cleanup(
    monkeypatch: pytest.MonkeyPatch, exc: Exception, expected: str
) -> None:
    conn = connection(monkeypatch, [])
    conn.search.side_effect = exc
    ctx = MagicMock()
    ctx.secret = AsyncMock(return_value=SecretStr("secret"))
    config = source()
    with pytest.raises(ResourceError, match=expected) as error:
        await user_profile.write_profile(ctx, config, REF, "one", {"description": ["after"]})
    assert "private" not in str(error.value)
    conn.unbind.assert_called_once()


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("exc", "expected"),
    [
        (LDAPInvalidCredentialsResult(result=49, message="private"), "invalid_secret"),
        (LDAPInsufficientAccessRightsResult(result=50, message="private"), "permission_denied"),
    ],
)
async def test_connect_native_errors_are_mapped(
    monkeypatch: pytest.MonkeyPatch, exc: Exception, expected: str
) -> None:
    def fail(*args: object) -> None:
        del args
        raise exc

    monkeypatch.setattr(user_profile, "_connect", fail)
    ctx = MagicMock()
    ctx.secret = AsyncMock(return_value=SecretStr("secret"))
    config = source()
    with pytest.raises(ResourceError, match=expected) as error:
        await user_profile.write_profile(ctx, config, REF, "one", {"description": ["after"]})
    assert "private" not in str(error.value)
