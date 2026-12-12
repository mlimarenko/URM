"""Загрузчик проверяется дважды: против настоящего, отдельно устанавливаемого
``urm-example-plugin`` (``tests/fixtures/example_plugin``, editable dev-зависимость
воркера — см. его ``pyproject.toml``) и, отдельно, против точки входа, чья
загрузка обязана провалиться."""

from __future__ import annotations

from importlib.metadata import EntryPoint
from pathlib import Path
from unittest.mock import patch

import pytest

from urm_worker.plugins import loader
from urm_worker.plugins.loader import PLUGIN_GROUP, PluginLoadError, load_manifest


@pytest.fixture(autouse=True)
def _isolated_loader_registry(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(loader, "_IDENTITIES", loader._IDENTITIES.copy())
    monkeypatch.setattr(loader, "_ROOTS", loader._ROOTS.copy())


_MOUNTED_ACTION = '''from pydantic import BaseModel, Field
from urm_worker.plugins import ActionContext, action

class Inputs(BaseModel):
    message: str = Field(description="Сообщение для проверки")

class Outputs(BaseModel):
    length: int

@action("mounted.check", inputs=Inputs, outputs=Outputs, example_output={"length": 4})
async def check(ctx: ActionContext, inputs: Inputs) -> Outputs:
    """Проверить сообщение без обращения к внешним системам."""
    return Outputs(length=len(inputs.message))
'''


def _mount(directory: Path, name: str = "checks", code: str = _MOUNTED_ACTION) -> Path:
    package = directory / name
    package.mkdir()
    (package / "__init__.py").write_text("from .operations import check\n", encoding="utf-8")
    (package / "operations.py").write_text(code, encoding="utf-8")
    return package


def test_mounted_packages_use_the_same_manifest_and_include_relative_actions(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _mount(tmp_path)
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path)
    manifest = load_manifest()
    mounted = next(plugin for plugin in manifest.plugins if plugin.package == "mounted.checks")
    assert [spec.name for spec in mounted.actions] == ["mounted.check"]
    assert mounted.providers == ()  # Tools need no external-system source provider.
    assert (
        mounted.actions[0].inputs.model_json_schema()["properties"]["message"]["description"]
        == "Сообщение для проверки"
    )
    assert "Проверить сообщение" in (mounted.actions[0].handler.__doc__ or "")
    assert any(plugin.package == "example" for plugin in manifest.plugins)


def test_mounted_code_is_not_hot_reloaded_before_worker_restart(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    package = _mount(tmp_path)
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path)
    first = load_manifest()
    original = next(spec for spec in first.actions if spec.name == "mounted.check")
    (package / "operations.py").write_text("raise RuntimeError('not reloaded')\n", encoding="utf-8")
    second = load_manifest()
    assert (
        next(spec for spec in second.actions if spec.name == "mounted.check").handler
        is original.handler
    )


def test_mounted_collision_with_an_installed_action_prevents_registration(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _mount(tmp_path, code=_MOUNTED_ACTION.replace("mounted.check", "example.create_user"))
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path)
    with pytest.raises(PluginLoadError, match=r"example\.create_user"):
        load_manifest()


def test_broken_mounted_import_is_not_skipped_or_exposed_in_error_text(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _mount(tmp_path, code="raise RuntimeError('private-fixture-text')\n")
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path)
    with pytest.raises(PluginLoadError) as error:
        load_manifest()
    assert "private-fixture-text" not in str(error.value)


def test_mounted_root_requires_packages_not_arbitrary_files(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    (tmp_path / "script.py").write_text("print('not loaded')\n", encoding="utf-8")
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path)
    with pytest.raises(PluginLoadError, match="Python-пакетом"):
        load_manifest()


def test_discovers_the_real_installed_example_plugin() -> None:
    manifest = load_manifest()

    packages = {plugin.package for plugin in manifest.plugins}
    assert "example" in packages


def test_example_plugin_contributes_exactly_its_own_provider_and_action() -> None:
    manifest = load_manifest()
    example = next(plugin for plugin in manifest.plugins if plugin.package == "example")

    assert [provider.kind for provider in example.providers] == ["directory.example"]
    assert [spec.name for spec in example.actions] == ["example.create_user"]


@pytest.mark.parametrize("kind", ["x" * 129, "bad\nprovider", " "])
def test_provider_kind_cannot_register_if_its_journal_source_would_be_rejected(
    kind: str,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    example = next(plugin for plugin in load_manifest().plugins if plugin.package == "example")
    monkeypatch.setattr(example.providers[0], "kind", kind)
    with pytest.raises(PluginLoadError, match="128"):
        load_manifest()


def test_provider_kind_at_the_journal_source_boundary_is_accepted(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    example = next(plugin for plugin in load_manifest().plugins if plugin.package == "example")
    kind = "x" * 128
    monkeypatch.setattr(example.providers[0], "kind", kind)
    action = next(spec for spec in load_manifest().actions if spec.name == "example.create_user")
    assert action.provider == kind


def test_discovered_action_and_provider_schemas_are_real_json_schemas() -> None:
    """Критерий выхода требует, чтобы найденные загрузчиком провайдер и
    действие несли настоящие JSON-схемы, а не просто присутствовали в
    манифесте — `model_json_schema()` должен работать на том, что вернул
    именно ``load_manifest()``, а не на модели, импортированной напрямую."""
    manifest = load_manifest()
    example = next(plugin for plugin in manifest.plugins if plugin.package == "example")
    provider = example.providers[0]
    spec = example.actions[0]

    provider_schema = provider.config_schema.model_json_schema()
    inputs_schema = spec.inputs.model_json_schema()
    outputs_schema = spec.outputs.model_json_schema()

    assert provider_schema["required"] == ["base_dn", "bind_password_ref"]
    assert inputs_schema["required"] == ["username", "bind_password_ref"]
    assert outputs_schema["required"] == ["created", "username"]


def test_reexported_base_class_and_plain_function_are_not_counted() -> None:
    """``ExampleDirectory`` реэкспортирует ``DirectoryProvider`` и определяет
    обычную функцию ``not_an_action`` — ни то ни другое не должно попасть в
    манифест (фильтр по ``__module__`` в ``loader._defined_in``)."""
    manifest = load_manifest()
    example = next(plugin for plugin in manifest.plugins if plugin.package == "example")

    assert len(example.providers) == 1
    assert len(example.actions) == 1


def test_broken_entry_point_raises_naming_the_package_not_silently_skipped() -> None:
    broken = EntryPoint(
        name="broken-plugin",
        value="urm_worker_test_module_that_does_not_exist",
        group=PLUGIN_GROUP,
    )

    with (
        patch("urm_worker.plugins.loader.entry_points", return_value=[broken]),
        pytest.raises(PluginLoadError, match="broken-plugin"),
    ):
        load_manifest()


def test_divergent_capabilities_fail_the_load_naming_package_and_difference() -> None:
    """``@action`` — единственный источник правды о наборе действий.

    Модуль ``example_plugin.divergent`` объявляет ``example.delete_user``
    в ``capabilities()`` без ``@action`` и наоборот несёт ``@action``
    ``example.reset_password``, которого нет в ``capabilities()``. Гейт
    загрузчика обязан назвать пакет и симметричную разность, а не собрать
    манифест с молча разошедшимся набором действий.
    """
    divergent = EntryPoint(
        name="divergent",
        value="example_plugin.divergent",
        group=PLUGIN_GROUP,
    )

    with (
        patch("urm_worker.plugins.loader.entry_points", return_value=[divergent]),
        pytest.raises(PluginLoadError) as excinfo,
    ):
        load_manifest()

    error = excinfo.value
    assert error.package == "divergent"
    assert error.divergence == frozenset({"example.delete_user", "example.reset_password"})
    assert "divergent" in str(error)
    assert "example.delete_user" in str(error)
    assert "example.reset_password" in str(error)


def test_duplicate_action_name_across_packages_is_refused() -> None:
    """Два пакета с одним именем действия — отказ, а не произвольная схема.

    ``example_plugin.duplicate`` объявляет ``example.create_user``, уже занятое
    ``example_plugin.plugin``; агрегат обязан назвать имя и оба пакета, иначе
    API сохранит одну схему из двух и рантайм разойдётся с publish (URM-136).
    """
    example = EntryPoint(name="example", value="example_plugin.plugin", group=PLUGIN_GROUP)
    duplicate = EntryPoint(
        name="duplicate",
        value="example_plugin.duplicate",
        group=PLUGIN_GROUP,
    )

    with (
        patch("urm_worker.plugins.loader.entry_points", return_value=[example, duplicate]),
        pytest.raises(PluginLoadError, match=r"example\.create_user"),
    ):
        load_manifest()


def test_duplicate_provider_kind_across_packages_is_refused() -> None:
    """Два пакета с одним ``kind`` провайдера — отказ по той же причине, что и
    дубликат имени действия: API держит одну ``config_schema`` на ``kind``."""
    example = EntryPoint(name="example", value="example_plugin.plugin", group=PLUGIN_GROUP)
    duplicate = EntryPoint(
        name="duplicate-provider",
        value="example_plugin.duplicate_provider",
        group=PLUGIN_GROUP,
    )

    with (
        patch("urm_worker.plugins.loader.entry_points", return_value=[example, duplicate]),
        pytest.raises(PluginLoadError, match=r"directory\.example"),
    ):
        load_manifest()


def test_no_entry_points_yields_an_empty_manifest() -> None:
    with patch("urm_worker.plugins.loader.entry_points", return_value=[]):
        manifest = load_manifest()

    assert manifest.plugins == ()
