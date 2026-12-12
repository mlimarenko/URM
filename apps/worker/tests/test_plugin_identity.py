"""Real package bytes, cached modules and read-only source imports."""

from __future__ import annotations

import importlib
import os
import py_compile
import shutil
import subprocess
import sys
from hashlib import sha256
from io import BytesIO
from pathlib import Path
from unittest.mock import MagicMock

import pytest
from pydantic import SecretStr

from urm_worker.internal_api import _manifest_payload
from urm_worker.plugins import ActionContext, SecretRef, identity, loader
from urm_worker.template_contract import ActionPin

_PLUGIN = """from pydantic import BaseModel
from urm_worker.plugins import ActionContext, action
class Inputs(BaseModel):
    pass
class Outputs(BaseModel):
    value: int
@action("identity.check", inputs=Inputs, outputs=Outputs, example_output={"value": 2})
async def check(ctx: ActionContext, inputs: Inputs) -> Outputs:
    from .later import VALUE
    return Outputs(value=VALUE)
"""


_EXPECTED_VALUE = 2


async def _unused_secret(_name: SecretRef) -> SecretStr:
    raise AssertionError("This package must not resolve secrets")


@pytest.fixture
def mounted(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setattr(loader, "_IDENTITIES", loader._IDENTITIES.copy())
    monkeypatch.setattr(loader, "_ROOTS", loader._ROOTS.copy())
    monkeypatch.setattr(sys, "meta_path", sys.meta_path.copy())
    package = tmp_path / "proof"
    package.mkdir()
    (package / "__init__.py").write_text(_PLUGIN)
    (package / "later.py").write_text("VALUE = 2\n")
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path)
    monkeypatch.setattr(loader, "entry_points", lambda **_kwargs: ())
    return package


def test_mount_repeated_discovery_preserves_identity(mounted: Path) -> None:
    first = loader.load_manifest().plugins[0]
    second = loader.load_manifest().plugins[0]
    assert first.content_digest == second.content_digest == identity.digest_tree(mounted)
    assert second.distribution_version is None


def test_form_check_declaration_is_part_of_the_pinned_identity(mounted: Path) -> None:
    manifest = loader.load_manifest().plugins[0]
    assert manifest.content_digest == identity.digest_tree(mounted)
    spec = manifest.actions[0]
    pin = ActionPin(
        name=spec.name,
        package=manifest.package,
        content_digest=manifest.content_digest,
        inputs_schema=spec.inputs.model_json_schema(),
        outputs_schema=spec.outputs.model_json_schema(),
        form_check=spec.form_check,
        undo=None,
    )
    assert loader.find_action(spec.name, expected=pin) == spec
    changed_capability = pin.model_copy(update={"form_check": True})
    with pytest.raises(loader.PluginLoadError, match="отличаются"):
        loader.find_action(spec.name, expected=changed_capability)


@pytest.mark.asyncio
async def test_explicit_form_check_survives_discovery_registration_and_pinned_invocation(
    mounted: Path,
) -> None:
    (mounted / "__init__.py").write_text(
        "from pydantic import BaseModel\n"
        "from urm_worker.plugins import action, FormCheckResult\n"
        "class Inputs(BaseModel):\n    candidate: str\n"
        '@action("proof.available", inputs=Inputs, outputs=FormCheckResult, form_check=True)\n'
        "async def available(ctx, inputs):\n"
        "    return FormCheckResult(valid=True, issues=[])\n"
    )
    manifest = loader.load_manifest()
    payload = _manifest_payload(manifest)["plugins"][0]
    declared = payload["actions"][0]
    assert declared["form_check"] is True
    pin = ActionPin(
        name=declared["name"],
        package=payload["package"],
        content_digest=payload["content_digest"],
        inputs_schema=declared["inputs_schema"],
        outputs_schema=declared["outputs_schema"],
        form_check=declared["form_check"],
        undo=None,
    )
    result = await loader.find_action(pin.name, expected=pin).invoke(
        ActionContext(secret_resolver=_unused_secret), {"candidate": "proposal"}
    )
    assert result.model_dump() == {"valid": True, "issues": []}


@pytest.mark.asyncio
async def test_lazy_import_ignores_stale_pyc_without_writing(mounted: Path) -> None:
    source = mounted / "later.py"
    source.write_text("VALUE = 1\n")
    cache_path = py_compile.compile(str(source), doraise=True)
    assert cache_path is not None
    cached = Path(cache_path)
    before = cached.read_bytes()
    stamp = source.stat()
    source.write_text("VALUE = 2\n")
    os.utime(source, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    spec = loader.find_action("identity.check")
    result = await spec.invoke(ActionContext(secret_resolver=_unused_secret), {})
    assert result.model_dump()["value"] == _EXPECTED_VALUE
    assert cached.read_bytes() == before


def test_digest_rejects_escaping_symlink(tmp_path: Path) -> None:
    package = tmp_path / "package"
    package.mkdir()
    (package / "__init__.py").write_text("VALUE = 1\n")
    external = tmp_path / "external.py"
    external.write_text("VALUE = 2\n")
    (package / "alias.py").symlink_to(external)
    with pytest.raises(identity.PluginIdentityError):
        identity.digest_tree(package)


def test_untracked_preimport_is_refused(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    package = tmp_path / "untracked_identity_probe"
    package.mkdir()
    source = package / "__init__.py"
    source.write_text("VALUE = 1\n")
    monkeypatch.syspath_prepend(str(tmp_path))
    importlib.import_module(package.name)
    source.write_text("VALUE = 2\n")
    try:
        with pytest.raises(identity.PluginIdentityError, match="уже импортирован"):
            identity.load_source_only(package.name, package)
    finally:
        sys.modules.pop(package.name, None)


def test_digest_is_relocatable_and_ignores_cache_and_mtime(mounted: Path, tmp_path: Path) -> None:
    expected = identity.digest_tree(mounted)
    relocated = tmp_path / "relocated"
    shutil.copytree(mounted, relocated)
    source = relocated / "__init__.py"
    os.utime(source, ns=(1, 1))
    cached = relocated / "__pycache__"
    cached.mkdir()
    (cached / "ignored.pyc").write_bytes(b"cached bytecode")
    (relocated / "ignored.pyo").write_bytes(b"optimized bytecode")
    assert identity.digest_tree(relocated) == expected


@pytest.mark.parametrize("relative", ["resource.json", "nested/module.py"])
def test_resources_and_nested_files_change_identity(mounted: Path, relative: str) -> None:
    target = mounted / relative
    target.parent.mkdir(exist_ok=True)
    target.write_text("first")
    expected = identity.digest_tree(mounted)
    target.write_text("other")
    assert identity.digest_tree(mounted) != expected


def test_changed_package_cannot_return_cached_handler(mounted: Path) -> None:
    loader.find_action("identity.check")
    (mounted / "later.py").write_text("VALUE = 9\n")
    with pytest.raises(loader.PluginLoadError, match="перезапуск"):
        loader.find_action("identity.check")


def test_entry_point_selection_is_part_of_identity(mounted: Path) -> None:
    (mounted / "first.py").write_text("VALUE = 1\n")
    (mounted / "other.py").write_text("VALUE = 2\n")
    assert identity.digest_tree(mounted, entry_module="first.py") != identity.digest_tree(
        mounted, entry_module="other.py"
    )


def test_deleted_source_prevents_cached_handler(mounted: Path) -> None:
    loader.find_action("identity.check")
    (mounted / "later.py").unlink()
    with pytest.raises(loader.PluginLoadError, match="перезапуск"):
        loader.find_action("identity.check")


def test_nested_action_module_keeps_top_level_owner(mounted: Path) -> None:
    nested = mounted / "nested"
    nested.mkdir()
    (nested / "__init__.py").write_text("")
    (nested / "actions.py").write_text(_PLUGIN)
    (mounted / "__init__.py").write_text("from .nested.actions import check\n")
    spec = loader.find_action("identity.check")
    assert spec.name == "identity.check"
    (nested / "actions.py").write_text(_PLUGIN + "\nCHANGED = True\n")
    with pytest.raises(loader.PluginLoadError, match="перезапуск"):
        loader.find_action("identity.check")


def test_mutation_during_import_fails_before_registration(mounted: Path) -> None:
    source = mounted / "__init__.py"
    source.write_text(
        _PLUGIN
        + "\nfrom pathlib import Path\n"
        + "Path(__file__).with_name('changed.txt').write_text('changed')\n"
    )
    with pytest.raises(loader.PluginLoadError, match="во время импорта"):
        loader.load_manifest()


def test_nonregular_files_are_refused(mounted: Path) -> None:
    os.mkfifo(mounted / "pipe")
    with pytest.raises(identity.PluginIdentityError, match="файлом или каталогом"):
        identity.digest_tree(mounted)


def test_file_hash_refuses_a_size_change_during_read() -> None:
    file_path = MagicMock(spec=Path)
    content = b"plugin source"
    file_path.stat.return_value.st_size = len(content) + 1
    file_path.open.return_value = BytesIO(content)
    hasher = sha256()

    with pytest.raises(identity.PluginIdentityError, match="во время вычисления"):
        identity._hash_file(hasher, file_path)


@pytest.mark.parametrize("operation", ["stat", "open"])
def test_file_hash_maps_io_failure_to_identity_refusal(operation: str) -> None:
    file_path = MagicMock(spec=Path)
    file_path.stat.return_value.st_size = 1
    error = OSError("unreadable plugin fixture")
    getattr(file_path, operation).side_effect = error
    hasher = sha256()

    with pytest.raises(identity.PluginIdentityError, match="не читается") as raised:
        identity._hash_file(hasher, file_path)

    assert raised.value.__cause__ is error


def test_fresh_process_adopts_new_identity_after_restart(mounted: Path) -> None:
    script = """import json, sys
from pathlib import Path
from urm_worker.plugins import loader
loader.PLUGIN_DIRECTORY = Path(sys.argv[1])
loader.entry_points = lambda **kwargs: ()
plugin = loader.load_manifest().plugins[0]
print(json.dumps({'digest': plugin.content_digest, 'version': plugin.distribution_version}))
"""
    before = subprocess.run(
        [sys.executable, "-c", script, str(mounted.parent)],
        check=True,
        capture_output=True,
        text=True,
        timeout=15,
    ).stdout
    (mounted / "later.py").write_text("VALUE = 9\n")
    after = subprocess.run(
        [sys.executable, "-c", script, str(mounted.parent)],
        check=True,
        capture_output=True,
        text=True,
        timeout=15,
    ).stdout
    assert before != after
