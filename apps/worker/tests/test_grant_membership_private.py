"""Grant claims dispatch through a frozen directory provider, not public actions."""

import sys
from importlib.metadata import EntryPoint
from pathlib import Path
from typing import Any, Protocol, cast
from uuid import UUID, uuid4

import httpx
import pytest
from pydantic import BaseModel, ValidationError

from urm_worker import grant_lifecycle as lifecycle
from urm_worker.grant_contract import AcquiredGrantWrite, PendingGrantWrite
from urm_worker.internal_api import claim_grant_write
from urm_worker.plugins import Secret, SecretRef, loader
from urm_worker.plugins.capabilities import MembershipWriteRequest
from urm_worker.plugins.resources import ResourceError

SOURCE = "11111111-2222-4333-8444-555555555555"
MEMBER = "00000000-0000-4000-8000-000000000001"
GROUP = "00000000-0000-4000-8000-000000000002"
GRANT = "33333333-3333-4333-8333-333333333333"
UUID_VERSION = 4
CLAIM_ATTEMPTS = 2


class FakeProvider(Protocol):
    calls: list[tuple[BaseModel, MembershipWriteRequest]]
    result: bool | str


def record() -> dict[str, Any]:
    return {
        "grant_id": GRANT,
        "member_ref": {"source_id": SOURCE, "resource_type": "user", "external_id": MEMBER},
        "group_ref": {"source_id": SOURCE, "resource_type": "group", "external_id": GROUP},
        "source_kind": "directory.test",
        "source_config": {"host": "synthetic"},
    }


def acquired_record(candidate: dict[str, Any] | None = None) -> dict[str, Any]:
    data = record() if candidate is None else dict(candidate)
    package, provider = next(
        (package, provider)
        for package in loader.load_manifest().plugins
        for provider in package.providers
        if provider.kind == data["source_kind"]
    )
    assert provider.resources is not None
    return {
        **data,
        "package": package.package,
        "content_digest": package.content_digest,
        "resource_spec": provider.resources.model_dump(mode="json"),
    }


@pytest.fixture
def provider(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, request: pytest.FixtureRequest
) -> type[FakeProvider]:
    name = f"grant_test_{uuid4().hex}"
    package = tmp_path / name
    package.mkdir()
    (package / "__init__.py").write_text("")
    (package / "plugin.py").write_text(
        """
from pydantic import BaseModel
from urm_worker.plugins.capabilities import (
    Capabilities, DirectoryProvider, MembershipWriteOutcome, Provider,
)
from urm_worker.plugins.resources import (
    ResourceAttributeSpec, ResourceProviderSpec, ResourceTypeSpec,
)

class Config(BaseModel):
    host: str

class TestProvider(DirectoryProvider):
    kind = "directory.test"
    config_schema = Config
    resources = ResourceProviderSpec(version=1, types=(ResourceTypeSpec(
        name="user", title="User", identity_attribute="id",
        attributes=(ResourceAttributeSpec(
            name="id", title="ID", value_type="string", mutation_class="protected"
        ),),
    ),))
    calls = []
    result = True

    def capabilities(self):
        return Capabilities()

    async def membership_write(self, ctx, config, request):
        self.calls.append((config, request))
        if self.result == "error":
            raise TimeoutError("uncertain directory result")
        if self.result == "invalid":
            return object()
        return MembershipWriteOutcome(changed=self.result)
""".replace(
            "class TestProvider(DirectoryProvider):",
            "class TestProvider(Provider):"
            if getattr(request, "param", "directory") == "resource"
            else "class TestProvider(DirectoryProvider):",
        )
    )
    monkeypatch.syspath_prepend(str(tmp_path))
    monkeypatch.setattr(
        loader,
        "entry_points",
        lambda **_kwargs: [EntryPoint(name=name, value=f"{name}.plugin", group="urm.plugins")],
    )
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path / "no-mounted-plugins")
    return cast("type[FakeProvider]", loader.load_manifest().providers[0])


def test_api_record_validation() -> None:
    parsed = PendingGrantWrite.model_validate(record())
    assert str(parsed.member_ref.source_id) == SOURCE
    assert parsed.member_ref.external_id == MEMBER
    for field, change in [
        ("group_ref", {"source_id": "99999999-9999-4999-8999-999999999999"}),
        ("member_ref", {"resource_type": "group"}),
        ("member_ref", {"external_id": MEMBER.upper().replace("-", "")}),
        ("member_ref", {"external_id": "uid=alice"}),
        ("member_ref", {"source_id": SOURCE.replace("-", "")}),
    ]:
        data = record()
        data[field].update(change)
        with pytest.raises(ValidationError):
            PendingGrantWrite.model_validate(data)


@pytest.mark.asyncio
async def test_api_claim_parses_wire_ref(provider: type[FakeProvider]) -> None:
    accepted = acquired_record()
    transport = httpx.MockTransport(
        lambda _request: httpx.Response(200, json={"claimed": True, "record": accepted})
    )
    parsed = await claim_grant_write(
        GRANT,
        operation_id=GROUP,
        kind="apply",
        api_url="http://api",
        internal_token="test",
        transport=transport,
    )
    assert parsed == AcquiredGrantWrite.model_validate(accepted)
    assert not provider.calls


@pytest.mark.asyncio
@pytest.mark.parametrize("field", ["package", "content_digest", "resource_spec"])
async def test_api_claim_requires_each_accepted_binding_field(
    provider: type[FakeProvider], field: str
) -> None:
    accepted = acquired_record()
    del accepted[field]
    transport = httpx.MockTransport(
        lambda _request: httpx.Response(200, json={"claimed": True, "record": accepted})
    )
    with pytest.raises(ValidationError):
        await claim_grant_write(
            GRANT,
            operation_id=GROUP,
            kind="apply",
            api_url="http://api",
            internal_token="test",
            transport=transport,
        )
    assert not provider.calls


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["apply", "remove"])
@pytest.mark.parametrize("result", [True, False, "error", "invalid"])
async def test_claimed_write_and_report(
    monkeypatch: pytest.MonkeyPatch, provider: type[FakeProvider], kind: str, result: bool | str
) -> None:
    provider.calls.clear()
    provider.result = result
    reports: list[dict[str, object]] = []
    operation_ids: list[str] = []

    async def claim(_grant: str, **kwargs: object) -> AcquiredGrantWrite | None:
        operation_ids.append(str(kwargs["operation_id"]))
        return (
            AcquiredGrantWrite.model_validate(acquired_record())
            if len(operation_ids) == 1
            else None
        )

    async def report(_grant: str, **kwargs: object) -> None:
        reports.append(kwargs)

    monkeypatch.setattr(lifecycle, "claim_grant_write", claim)
    monkeypatch.setattr(
        lifecycle, "report_grant_apply" if kind == "apply" else "report_grant_removed", report
    )
    run = lifecycle.apply_grant_membership if kind == "apply" else lifecycle.remove_grant_membership
    observed = await run(GRANT, api_url="http://api", internal_token="test")
    assert await run(GRANT, api_url="http://api", internal_token="test") == "unclaimed"
    assert len(provider.calls) == 1
    config, request = provider.calls[0]
    assert config.model_dump()["host"] == "synthetic"
    assert request.kind == kind
    assert request.member_ref.external_id == MEMBER
    assert request.group_ref.external_id == GROUP
    assert len(set(operation_ids)) == CLAIM_ATTEMPTS
    assert all(UUID(item).version == UUID_VERSION for item in operation_ids)
    assert len(reports) == 1
    assert reports[0]["operation_id"] == operation_ids[0]
    assert reports[0]["ok"] is (result is True or result is False)
    if kind == "apply":
        assert reports[0]["owned"] is (result is True)
        assert observed == (
            "written" if result is True else "preexisting" if result is False else "failed"
        )
    else:
        assert observed == ("removed" if isinstance(result, bool) else "failed")


@pytest.mark.asyncio
@pytest.mark.parametrize("kind", ["apply", "remove"])
async def test_openldap_refusal_never_reports_effect_success(
    monkeypatch: pytest.MonkeyPatch, kind: str
) -> None:
    data = record()
    data.update(
        source_kind="directory.ldap",
        source_config={
            "dialect": "openldap",
            "mode": "ldaps",
            "hosts": ["directory.invalid"],
            "base_dn": "dc=example,dc=test",
            "bind_dn": "cn=service,dc=example,dc=test",
            "bind_password_ref": "membership-test-secret",
            "allow_writes": True,
        },
    )
    data = acquired_record(data)

    async def claim(_grant: str, **_kwargs: object) -> AcquiredGrantWrite:
        return AcquiredGrantWrite.model_validate(data)

    async def no_secret(_ref: SecretRef) -> Secret:
        pytest.fail("unsupported membership must not resolve credentials")

    reports: list[dict[str, object]] = []

    async def report(_grant: str, **kwargs: object) -> None:
        reports.append(kwargs)

    monkeypatch.setattr(lifecycle, "claim_grant_write", claim)
    monkeypatch.setattr(lifecycle, "secret_resolver", lambda **_kwargs: no_secret)
    monkeypatch.setattr(
        lifecycle, "report_grant_apply" if kind == "apply" else "report_grant_removed", report
    )
    run = lifecycle.apply_grant_membership if kind == "apply" else lifecycle.remove_grant_membership
    assert await run(GRANT, api_url="http://api", internal_token="test") == "failed"
    assert len(reports) == 1
    assert reports[0]["ok"] is False
    assert "unsupported" in str(reports[0]["error"])
    if kind == "apply":
        assert reports[0]["owned"] is False


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("change", "code"),
    [
        ("package", "unsupported"),
        ("kind", "unsupported"),
        ("digest", "identity_mismatch"),
        ("malformed_digest", "identity_mismatch"),
        ("spec", "identity_mismatch"),
        ("code", "identity_mismatch"),
    ],
)
async def test_accepted_binding_refuses_drift_before_config_secrets_and_io(
    monkeypatch: pytest.MonkeyPatch, provider: type[FakeProvider], change: str, code: str
) -> None:
    data = acquired_record()
    # Config would fail if pin selection did not happen first.
    data["source_config"] = {"unaccepted": "invalid configuration"}
    if change == "package":
        data["package"] = "missing-provider-package"
    elif change == "kind":
        data["source_kind"] = "directory.missing"
    elif change == "digest":
        data["content_digest"] = "sha256:" + "0" * 64
    elif change == "malformed_digest":
        data["content_digest"] = "invalid"
    elif change == "spec":
        data["resource_spec"]["types"][0]["title"] = "Different accepted descriptor"
    else:
        module_file = sys.modules[provider.__module__].__file__
        assert module_file is not None
        path = Path(module_file)
        path.write_text(path.read_text() + "\n# changed installed bytes\n")

    async def claim(_grant: str, **_kwargs: object) -> AcquiredGrantWrite:
        return AcquiredGrantWrite.model_validate(data)

    reports: list[dict[str, object]] = []

    async def report(_grant: str, **kwargs: object) -> None:
        reports.append(kwargs)

    def no_secret(**_kwargs: object) -> None:
        pytest.fail("provider selection must precede secret resolver")

    monkeypatch.setattr(lifecycle, "claim_grant_write", claim)
    monkeypatch.setattr(lifecycle, "report_grant_apply", report)
    monkeypatch.setattr(lifecycle, "secret_resolver", no_secret)
    provider.calls.clear()
    assert (
        await lifecycle.apply_grant_membership(GRANT, api_url="http://api", internal_token="test")
        == "failed"
    )
    assert not provider.calls
    assert reports[0]["ok"] is False
    assert reports[0]["owned"] is False
    assert code in str(reports[0]["error"])


@pytest.mark.asyncio
@pytest.mark.parametrize("provider", ["resource"], indirect=True)
async def test_resource_provider_without_directory_capability_is_not_invoked(
    monkeypatch: pytest.MonkeyPatch, provider: type[FakeProvider]
) -> None:
    accepted = AcquiredGrantWrite.model_validate(acquired_record())

    def no_secret(**_kwargs: object) -> None:
        pytest.fail("directory capability must be checked before resolving secrets")

    monkeypatch.setattr(lifecycle, "secret_resolver", no_secret)
    with pytest.raises(ResourceError, match="unsupported"):
        await lifecycle._write_membership(
            accepted, "apply", api_url="http://api", internal_token="test"
        )
    assert not provider.calls


@pytest.mark.asyncio
async def test_invalid_claim_is_rejected_before_provider_and_secrets(
    monkeypatch: pytest.MonkeyPatch, provider: type[FakeProvider]
) -> None:
    valid = AcquiredGrantWrite.model_validate(acquired_record())
    invalid = valid.model_copy(
        update={"member_ref": valid.member_ref.model_copy(update={"external_id": "not-a-uuid"})}
    )
    reports: list[dict[str, object]] = []

    async def claim(_grant: str, **_kwargs: object) -> AcquiredGrantWrite:
        return invalid

    async def report(_grant: str, **kwargs: object) -> None:
        reports.append(kwargs)

    def no_provider(_pin: loader.ResourceProviderPin) -> None:
        pytest.fail("invalid claim must not load a provider")

    def no_secret(**_kwargs: object) -> None:
        pytest.fail("invalid claim must not resolve secrets")

    monkeypatch.setattr(lifecycle, "claim_grant_write", claim)
    monkeypatch.setattr(lifecycle, "report_grant_apply", report)
    monkeypatch.setattr(lifecycle, "select_resource_provider", no_provider)
    monkeypatch.setattr(lifecycle, "secret_resolver", no_secret)
    assert (
        await lifecycle.apply_grant_membership(GRANT, api_url="http://api", internal_token="test")
        == "failed"
    )
    assert reports[0]["ok"] is False
    assert reports[0]["owned"] is False
    assert not provider.calls
