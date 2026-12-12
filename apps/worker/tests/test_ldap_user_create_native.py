from __future__ import annotations

import asyncio
import base64
import xml.etree.ElementTree as ET
from collections.abc import Callable
from typing import Any, cast
from uuid import UUID, uuid4

import ldap3
import pytest
from ldap3.protocol.rfc4511 import Control, SearchResultEntry
from ldap3.strategy.base import BaseStrategy
from pyasn1.codec.ber.encoder import encode
from pydantic import SecretStr, ValidationError
from urm_directory_ldap import add_proof, group_managed, user_create
from urm_directory_ldap.adws_codec import decode_document
from urm_directory_ldap.adws_create import AdwsError, CreatedIdentity, CreateRequest
from urm_directory_ldap.plugin import LdapConfig
from urm_directory_ldap.resource_read import _search

from urm_worker.plugins.context import SecretRef
from urm_worker.plugins.resources import ResourceError


def _config(dialect: str = "openldap", **extra: object) -> LdapConfig:
    return LdapConfig.model_validate(
        {
            "dialect": dialect,
            "mode": "ldaps",
            "hosts": ["example.test"],
            "base_dn": "dc=example,dc=test",
            "bind_dn": "cn=bind,dc=example,dc=test",
            "bind_password_ref": SecretRef("secret://bind"),
            "allow_writes": True,
            **extra,
        }
    )


def _values() -> dict[str, object]:
    return {
        "login_names": ["sample"],
        "given_names": ["Sample"],
        "surnames": ["User"],
        "mail_addresses": ["sample@example.test"],
    }


@pytest.mark.asyncio
async def test_ad_create_without_initial_state_refuses_before_connection(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        user_create, "_connect", lambda *_args: (_ for _ in ()).throw(AssertionError("io"))
    )
    config = _config(
        "active_directory", adws_host="adws.example.test", adws_username="svc@example.test"
    )
    source_id = uuid4()
    values = _values()
    bind_password = SecretStr("bind")
    with pytest.raises(ResourceError) as error:
        await user_create.create_user(
            config,
            source_id,
            values,
            bind_password,
        )
    assert error.value.code == "conflict"


@pytest.mark.parametrize("policy", ["true", 1, 0])
def test_create_policy_rejects_non_boolean(policy: object) -> None:
    with pytest.raises(ValidationError):
        _config("active_directory", user_create_enabled=policy)


@pytest.mark.parametrize("policy", [True, False])
def test_create_policy_rejects_openldap(policy: bool) -> None:
    with pytest.raises(ValidationError):
        _config("openldap", user_create_enabled=policy)


@pytest.mark.asyncio
@pytest.mark.parametrize("password", [None, SecretStr("")])
async def test_enabled_requires_nonempty_resolved_password_before_connection(
    monkeypatch: pytest.MonkeyPatch, password: SecretStr | None
) -> None:
    monkeypatch.setattr(
        user_create, "_connect", lambda *_args: (_ for _ in ()).throw(AssertionError("io"))
    )
    config = _config(
        "active_directory",
        adws_host="adws.example.test",
        adws_username="svc@example.test",
        user_create_enabled=True,
    )
    source_id = uuid4()
    values = _values()
    bind_password = SecretStr("bind")
    with pytest.raises(ResourceError) as error:
        await user_create.create_user(
            config,
            source_id,
            values,
            bind_password,
            password,
        )
    assert error.value.code == "conflict"


class Connection:
    strategy_type = ldap3.SYNC
    bound = True

    def __init__(self) -> None:
        self.identifier = str(uuid4())
        self.socket = object()
        self.calls: list[object] = []
        self.failure: str | None = None
        self.result: dict[str, Any] = {}
        self.response: list[dict[str, str]] = []

    def add(
        self, dn: str, *, object_class: object, attributes: object, controls: list[Any]
    ) -> bool:
        del dn, object_class, attributes
        self.calls.append(controls[0])
        if self.failure == "lost":
            raise ConnectionError("lost")
        if self.failure == "conflict":
            self.result = {"result": 68}
            return False
        attrs = {
            "objectClass": ["top", "person", "organizationalPerson", "inetOrgPerson"],
            "entryUUID": [self.identifier],
            "entryCSN": ["20261104000000.000000Z#000000#000#000000"],
            "uid": ["sample"],
            "cn": ["Sample User"],
            "givenName": ["Sample"],
            "sn": ["User"],
            "mail": ["sample@example.test"],
        }
        if self.failure == "hidden":
            del attrs["entryUUID"]
        elif self.failure == "invalid_uuid":
            attrs["entryUUID"] = ["invalid"]
        elif self.failure == "missing_revision":
            del attrs["entryCSN"]
        elif self.failure == "nil_guid":
            attrs["entryUUID"] = [str(UUID(int=0))]
        elif self.failure == "wrong_values":
            attrs["givenName"] = ["Different"]
        self.result = {
            "result": 0,
            "controls": {add_proof.POST_READ_CONTROL: {"value": {"result": attrs}}},
        }
        if self.failure == "missing_control":
            self.result = {"result": 0}
        return True

    def unbind(self) -> None:
        pass


@pytest.fixture
def connection(monkeypatch: pytest.MonkeyPatch) -> Connection:
    instance = Connection()
    monkeypatch.setattr(user_create, "_connect", lambda *_: instance)
    monkeypatch.setattr(user_create, "_search", lambda *_args, **_kwargs: [])
    return instance


@pytest.mark.asyncio
@pytest.mark.parametrize("outcome", ["visible", "ambiguous", "incomplete", "error", "empty"])
async def test_visible_login_collision_preflight(
    connection: Connection, monkeypatch: pytest.MonkeyPatch, outcome: str
) -> None:
    observed: list[tuple[str, str, object]] = []

    def search(base: str, query: str, **kwargs: object) -> bool:
        observed.append((base, query, kwargs.get("search_scope")))
        connection.result = {
            "result": 4 if outcome == "incomplete" else 50 if outcome == "error" else 0
        }
        rows: list[dict[str, str]] = []
        if outcome == "visible":
            rows = [{"type": "searchResEntry", "dn": "uid=sample,ou=other,dc=example,dc=test"}]
        if outcome == "ambiguous":
            rows = [
                {"type": "searchResEntry", "dn": "uid=sample,ou=a,dc=example,dc=test"},
                {"type": "searchResEntry", "dn": "uid=sample,ou=b,dc=example,dc=test"},
            ]
        connection.response = rows
        return outcome not in {"incomplete", "error"}

    monkeypatch.setattr(connection, "search", search, raising=False)
    monkeypatch.setattr(user_create, "_search", _search)
    if outcome == "empty":
        resource = await user_create.create_user(_config(), uuid4(), _values(), SecretStr("bind"))
        assert resource.ref.external_id == connection.identifier
        assert len(connection.calls) == 1
    else:
        config = _config()
        source_id = uuid4()
        values = _values()
        bind_password = SecretStr("bind")
        with pytest.raises(ResourceError) as error:
            await user_create.create_user(config, source_id, values, bind_password)
        assert error.value.code == "conflict"
        assert not connection.calls
    assert observed == [("dc=example,dc=test", "(uid=sample)", ldap3.SUBTREE)]


@pytest.mark.asyncio
async def test_add_returns_only_receipt_identity(connection: Connection) -> None:
    source = uuid4()
    created = await user_create.create_user(
        _config(), source, _values(), SecretStr("bind"), SecretStr("private")
    )
    old_id = connection.identifier
    connection.identifier = str(uuid4())
    assert created.ref.external_id == old_id
    assert created.ref.source_id == source
    assert created.version
    assert "private" not in created.model_dump_json()
    control: Any = connection.calls[0]
    assert str(control["controlType"]) == add_proof.POST_READ_CONTROL
    assert bool(control["criticality"])


def test_real_ldap3_post_read_decoder_produces_correlated_identity() -> None:
    identifier = str(uuid4())
    entry = SearchResultEntry()
    entry["object"] = "uid=sample,dc=example,dc=test"
    values = {
        "objectClass": ["top", "person", "organizationalPerson", "inetOrgPerson"],
        "entryUUID": [identifier],
        "entryCSN": ["20261104000000.000000Z#000000#000#000000"],
        "uid": ["sample"],
        "cn": ["Sample User"],
        "givenName": ["Sample"],
        "sn": ["User"],
        "mail": ["sample@example.test"],
    }
    for index, (name, items) in enumerate(values.items()):
        entry["attributes"][index]["type"] = name
        for position, item in enumerate(items):
            entry["attributes"][index]["vals"][position] = item
    control = Control()
    control["controlType"] = add_proof.POST_READ_CONTROL
    control["controlValue"] = encode(entry)
    decode = cast(Callable[[object], tuple[str, object]], BaseStrategy.decode_control)
    oid, decoded = decode(control)
    resource = user_create._receipt(
        {"controls": {oid: decoded}},
        _config(),
        uuid4(),
        "uid=sample,dc=example,dc=test",
        cast(dict[str, list[str]], _values()),
    )
    assert resource.ref.external_id == identifier


@pytest.mark.asyncio
@pytest.mark.parametrize(("enabled", "has_password"), [(True, True), (False, True), (False, False)])
async def test_ad_create_uses_adws_and_base64_password(
    monkeypatch: pytest.MonkeyPatch,
    enabled: bool,
    has_password: bool,
) -> None:
    parent_guid, created_guid, source = uuid4(), uuid4(), uuid4()
    requests: list[object] = []
    credential = SecretStr("bind")
    new_password = SecretStr("private")

    class _Transport:
        def __enter__(self) -> _Transport:
            return self

        def __exit__(self, *_exc: object) -> None:
            return None

        def create(self, request: object, *, on_dispatch: object = None) -> CreatedIdentity:
            del on_dispatch
            requests.append(request)
            assert isinstance(request, CreateRequest)
            return CreatedIdentity(guid=created_guid, message_id=request.message_id)

    connection = Connection()
    monkeypatch.setattr(
        connection,
        "add",
        lambda *_a, **_k: (_ for _ in ()).throw(AssertionError("LDAP Add")),
    )
    monkeypatch.setattr(user_create, "_connect", lambda *_args: connection)
    monkeypatch.setattr(group_managed, "_parent_guid", lambda *_args: parent_guid)
    monkeypatch.setattr(user_create, "AdwsTransport", lambda _endpoint, _credential: _Transport())
    result = await user_create.create_user(
        _config(
            "active_directory",
            adws_host="adws.example.test",
            adws_username="svc@example.test",
            user_create_enabled=enabled,
        ),
        source,
        _values(),
        credential,
        new_password if has_password else None,
    )
    assert result.ref.external_id == str(created_guid)
    assert result.ref.source_id == source
    assert result.version is None
    assert result.attributes["dn"] == "CN=Sample User,dc=example,dc=test"
    assert len(requests) == 1
    request = requests[0]
    assert isinstance(request, CreateRequest)
    encoded = base64.b64encode('"private"'.encode("utf-16-le"))
    xml, _ = decode_document(request.document)
    root = ET.fromstring(xml)
    ns = {
        "imda": "http://schemas.microsoft.com/2006/11/IdentityManagement/DirectoryAccess",
        "ad": "http://schemas.microsoft.com/2008/1/ActiveDirectory",
    }
    pairs = {}
    for pair in root.findall(".//imda:AttributeTypeAndValue", ns):
        name = pair.find("imda:AttributeType", ns)
        value = pair.find("imda:AttributeValue/ad:value", ns)
        assert name is not None
        assert value is not None
        pairs[name.text] = value
    uac = pairs["addata:userAccountControl"]
    assert uac.text == ("512" if enabled else "514")
    assert uac.attrib["{http://www.w3.org/2001/XMLSchema-instance}type"] == "xsd:string"
    if has_password:
        pwd = pairs["addata:unicodePwd"]
        assert pwd.text == encoded.decode()
        assert pwd.attrib["{http://www.w3.org/2001/XMLSchema-instance}type"] == "xsd:base64Binary"
    else:
        assert "addata:unicodePwd" not in pairs
    assert b"CN=Sample User,dc=example,dc=test" not in request.document
    assert str(parent_guid).encode() in request.document


@pytest.mark.asyncio
async def test_ad_create_without_adws_refuses_before_io(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        user_create, "_connect", lambda *_args: (_ for _ in ()).throw(AssertionError("io"))
    )
    config = _config("active_directory")
    source_id = uuid4()
    values = _values()
    bind_password = SecretStr("bind")
    with pytest.raises(ResourceError) as error:
        await user_create.create_user(config, source_id, values, bind_password)
    assert error.value.code == "unsupported"


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("effect_possible", "code", "expected"),
    [
        (False, "unsupported", "unsupported"),
        (False, "invalid_secret", "conflict"),
        (True, "effect_unknown", "effect_unknown"),
    ],
)
async def test_adws_failure_keeps_the_effect_boundary(
    monkeypatch: pytest.MonkeyPatch,
    effect_possible: bool,
    code: str,
    expected: str,
) -> None:
    class _Transport:
        def __enter__(self) -> _Transport:
            return self

        def __exit__(self, *_exc: object) -> None:
            return None

        def create(self, _request: object, *, on_dispatch: object = None) -> CreatedIdentity:
            del on_dispatch
            raise AdwsError(code, stage="test", effect_possible=effect_possible)  # type: ignore[arg-type]

    monkeypatch.setattr(user_create, "_connect", lambda *_args: Connection())
    monkeypatch.setattr(group_managed, "_parent_guid", lambda *_args: uuid4())
    monkeypatch.setattr(user_create, "AdwsTransport", lambda _endpoint, _credential: _Transport())
    config = _config(
        "active_directory",
        adws_host="adws.example.test",
        adws_username="svc@example.test",
        user_create_enabled=False,
    )
    source_id = uuid4()
    values = _values()
    bind_password = SecretStr("bind")
    with pytest.raises(ResourceError) as error:
        await user_create.create_user(
            config,
            source_id,
            values,
            bind_password,
        )
    assert error.value.code == expected


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("failure", "expected"),
    [
        ("lost", "effect_unknown"),
        ("hidden", "effect_unknown"),
        ("missing_control", "effect_unknown"),
        ("invalid_uuid", "effect_unknown"),
        ("missing_revision", "effect_unknown"),
        ("nil_guid", "effect_unknown"),
        ("wrong_values", "effect_unknown"),
        ("conflict", "conflict"),
    ],
)
async def test_failed_add_never_claims_identity(
    connection: Connection, failure: str, expected: str
) -> None:
    connection.failure = failure
    config = _config()
    source_id = uuid4()
    values = _values()
    bind_password = SecretStr("bind")
    with pytest.raises(ResourceError) as error:
        await user_create.create_user(config, source_id, values, bind_password)
    assert error.value.code == expected
    assert len(connection.calls) == 1


@pytest.mark.asyncio
async def test_ad_without_endpoint_never_adds(
    connection: Connection,
) -> None:
    config = _config("active_directory")
    source_id = uuid4()
    values = _values()
    bind_password = SecretStr("bind")
    with pytest.raises(ResourceError) as error:
        await user_create.create_user(config, source_id, values, bind_password)
    assert error.value.code == "unsupported"
    assert not connection.calls


@pytest.mark.asyncio
async def test_cancelled_before_send_re_raises(monkeypatch: pytest.MonkeyPatch) -> None:
    async def cancelled(*_args: object, **_kwargs: object) -> object:
        raise asyncio.CancelledError

    monkeypatch.setattr(asyncio, "to_thread", cancelled)
    config = _config()
    source_id = uuid4()
    values = _values()
    bind_password = SecretStr("bind")
    with pytest.raises(asyncio.CancelledError):
        await user_create.create_user(config, source_id, values, bind_password)
