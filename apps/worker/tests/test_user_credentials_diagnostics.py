"""Safe stage-only diagnostics for managed credential modify/readback."""

from __future__ import annotations

import logging
from datetime import UTC, datetime
from typing import cast
from uuid import UUID

import ldap3
import pytest
from ldap3.core.exceptions import LDAPNoSuchObjectResult
from urm_directory_ldap import user_credentials
from urm_directory_ldap.plugin import LdapConfig

from urm_worker.plugins.resources import (
    ResourceError,
    ResourceFreshness,
    ResourceObject,
    ResourceRef,
)

REF = ResourceRef(
    source_id=UUID(int=1),
    resource_type="user",
    external_id="550e8400-e29b-41d4-a716-446655440000",
)
SENTINEL = "do-not-log-this-secret"


def _config() -> LdapConfig:
    return LdapConfig.model_validate(
        {
            "dialect": "openldap",
            "mode": "ldaps",
            "hosts": ["unused"],
            "base_dn": "dc=example,dc=test",
            "bind_dn": "cn=bind,dc=example,dc=test",
            "bind_password_ref": "unused",
            "allow_writes": True,
        }
    )


def _observation(*, version: str | None = "two", ref: ResourceRef = REF) -> ResourceObject:
    return ResourceObject(
        ref=ref,
        attributes={"id": ref.external_id, "dn": "uid=user,dc=example,dc=test"},
        version=version,
        freshness=ResourceFreshness(origin="live", observed_at=datetime.now(UTC)),
    )


class _Conn:
    def __init__(self, result: object = 50) -> None:
        self.result = {"result": result}
        self.strategy_type = "SYNC"
        self.bound = True

    def unbind(self) -> None:
        pass


def _install(monkeypatch: pytest.MonkeyPatch, conn: _Conn) -> None:
    monkeypatch.setattr(user_credentials, "_connect", lambda *_a: conn)
    monkeypatch.setattr(user_credentials, "_prepare", lambda _c: None)
    monkeypatch.setattr(user_credentials, "_root", lambda _c: None)
    monkeypatch.setattr(
        user_credentials, "managed_observe", lambda *_a, **_k: _observation(version="one")
    )
    monkeypatch.setattr(user_credentials, "_assertion_control", lambda _f: object())
    monkeypatch.setattr(user_credentials, "protect_bind_identity", lambda *_a, **_k: None)


def _assert_safe(caplog: pytest.LogCaptureFixture) -> None:
    assert SENTINEL not in caplog.text
    assert "uid=user" not in caplog.text
    assert "dc=example" not in caplog.text
    assert "secret://" not in caplog.text


def test_modify_resource_error_logs_stage_code_and_result(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    conn = _Conn(50)
    _install(monkeypatch, conn)
    failure = ResourceError("conflict")

    def modify(*_args: object, **_kwargs: object) -> None:
        raise failure

    monkeypatch.setattr(user_credentials, "_modify", modify)
    ldap_config = _config()
    with (
        caplog.at_level(logging.WARNING, logger=user_credentials.__name__),
        pytest.raises(ResourceError) as raised,
    ):
        user_credentials._apply_sync(ldap_config, "bind", REF, "one", SENTINEL)
    assert raised.value is failure
    assert "stage=modify" in caplog.text
    assert "code=conflict" in caplog.text
    assert "ldap_result=50" in caplog.text
    _assert_safe(caplog)


def test_modify_raw_exception_logs_class_only(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    _install(monkeypatch, _Conn("not-an-int"))

    def modify(*_args: object, **_kwargs: object) -> None:
        raise RuntimeError(f"body {SENTINEL}")

    monkeypatch.setattr(user_credentials, "_modify", modify)
    ldap_config = _config()
    with (
        caplog.at_level(logging.WARNING, logger=user_credentials.__name__),
        pytest.raises(RuntimeError),
    ):
        user_credentials._apply_sync(ldap_config, "bind", REF, "one", SENTINEL)
    assert "stage=modify" in caplog.text
    assert "class=RuntimeError" in caplog.text
    assert "ldap_result=None" in caplog.text
    _assert_safe(caplog)


@pytest.mark.parametrize(
    ("failure", "token"),
    [
        (ResourceError("unavailable"), "code=unavailable"),
        (RuntimeError(f"body {SENTINEL}"), "class=RuntimeError"),
    ],
)
def test_observe_failure_logs_stage_and_same_outcome(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    failure: Exception,
    token: str,
) -> None:
    monkeypatch.setattr(
        user_credentials,
        "_observe",
        lambda *_a, **_k: (_ for _ in ()).throw(failure),
    )
    ldap_config = _config()
    connection = cast(ldap3.Connection, _Conn())
    with (
        caplog.at_level(logging.WARNING, logger=user_credentials.__name__),
        pytest.raises(ResourceError, match="effect_unknown"),
    ):
        user_credentials._readback(ldap_config, connection, REF, "one")
    assert "stage=observe" in caplog.text
    assert token in caplog.text
    _assert_safe(caplog)


@pytest.mark.parametrize(
    ("version", "reason"),
    [(None, "reason=absent"), ("one", "reason=unchanged")],
)
def test_version_failure_logs_reason_only(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    version: str | None,
    reason: str,
) -> None:
    monkeypatch.setattr(
        user_credentials, "_observe", lambda *_a, **_k: _observation(version=version)
    )
    ldap_config = _config()
    connection = cast(ldap3.Connection, _Conn())
    with (
        caplog.at_level(logging.WARNING, logger=user_credentials.__name__),
        pytest.raises(ResourceError, match="effect_unknown"),
    ):
        user_credentials._readback(ldap_config, connection, REF, "one")
    assert "stage=version" in caplog.text
    assert reason in caplog.text
    assert "one" not in caplog.text
    _assert_safe(caplog)


def test_identity_failure_does_not_misreport_missing_version(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    other = REF.model_copy(update={"external_id": "550e8400-e29b-41d4-a716-446655440001"})
    monkeypatch.setattr(user_credentials, "_observe", lambda *_a, **_k: _observation(ref=other))
    ldap_config = _config()
    connection = cast(ldap3.Connection, _Conn())
    with (
        caplog.at_level(logging.WARNING, logger=user_credentials.__name__),
        pytest.raises(ResourceError, match="effect_unknown"),
    ):
        user_credentials._readback(ldap_config, connection, REF, "one")
    assert "stage=identity reason=mismatch" in caplog.text
    assert "stage=version" not in caplog.text
    assert REF.external_id not in caplog.text
    assert other.external_id not in caplog.text
    _assert_safe(caplog)


class _AbsentBindConn(_Conn):
    """The bind principal has no directory entry (an OpenLDAP rootDN)."""

    auto_referrals = True

    def search(self, dn: str, *_args: object, **_kwargs: object) -> bool:
        raise LDAPNoSuchObjectResult(
            result=32,
            description="noSuchObject",
            dn=dn,
            message="",
            response_type="searchResDone",
        )


def test_apply_accepts_bind_principal_without_entry(monkeypatch: pytest.MonkeyPatch) -> None:
    """An absent bind entry is definite absence, not a failed pre-effect read."""
    conn = _AbsentBindConn(0)
    monkeypatch.setattr(user_credentials, "_connect", lambda *_a: conn)
    monkeypatch.setattr(user_credentials, "_prepare", lambda _c: None)
    monkeypatch.setattr(user_credentials, "_root", lambda _c: None)
    monkeypatch.setattr(
        user_credentials, "managed_observe", lambda *_a, **_k: _observation(version="one")
    )
    monkeypatch.setattr(user_credentials, "managed_assertion", lambda *_a, **_k: "(&(entryUUID=x))")
    monkeypatch.setattr(user_credentials, "_modify", lambda *_a, **_k: None)
    after = _observation(version="two")
    monkeypatch.setattr(user_credentials, "_readback", lambda *_a, **_k: after)
    observed, changed = user_credentials._apply_sync(_config(), "bind", REF, "one", SENTINEL)
    assert observed is after
    assert changed == ("password",)
