"""Validate the downloadable onboarding starter through the real plugin loader."""

from __future__ import annotations

import shutil
from pathlib import Path

import pytest

from urm_worker.plugins import ActionContext, Secret, SecretRef, loader


def _starter_path() -> Path | None:
    for parent in Path(__file__).resolve().parents:
        candidate = parent / "apps/web/public/examples/onboarding/__init__.py"
        if candidate.is_file():
            return candidate
    return None


@pytest.fixture(autouse=True)
def _isolated_loader_registry(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(loader, "_IDENTITIES", loader._IDENTITIES.copy())
    monkeypatch.setattr(loader, "_ROOTS", loader._ROOTS.copy())


async def _resolver(_ref: SecretRef) -> Secret:
    raise AssertionError("the onboarding starter is pure and must not resolve secrets")


@pytest.mark.asyncio
async def test_mounted_onboarding_starter_loads_defaults_and_runs_dry_run(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    starter = _starter_path()
    if starter is None:
        pytest.skip("downloadable web starter is outside the worker-only build context")
    package = tmp_path / "onboarding"
    package.mkdir()
    shutil.copyfile(starter, package / "__init__.py")
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path)

    manifest = loader.load_manifest()
    plugin = next(plugin for plugin in manifest.plugins if plugin.package == "mounted.onboarding")
    assert [spec.name for spec in plugin.actions] == ["onboarding.prepare"]
    assert plugin.providers == ()

    spec = loader.find_action("onboarding.prepare")
    input_schema = spec.inputs.model_json_schema()
    assert input_schema["required"] == ["login"]
    assert input_schema["properties"]["department"]["default"] == "IT"
    assert "handle" in spec.outputs.model_json_schema()["properties"]

    context = ActionContext(secret_resolver=_resolver)
    default = await spec.invoke(context, {"login": "ada"})
    assert default.model_dump() == {"handle": "it/ada"}
    explicit = await spec.invoke(context, {"login": " Ada ", "department": "Finance"})
    assert explicit.model_dump() == {"handle": "finance/ada"}
    dry_run = await spec.invoke(
        context,
        {"login": "grace", "department": "Finance"},
        dry_run=True,
    )
    assert dry_run.model_dump() == {"handle": "it/ada"}
