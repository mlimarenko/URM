"""Загрузчик плагинов: точки входа группы ``urm.plugins`` → ``Manifest``.

Пакет плагина регистрирует точку входа
``[project.entry-points."urm.plugins"]`` со значением — dotted-путём к модулю
без ``:атрибут``; загрузчик импортирует этот модуль **только исходником**
(``urm_worker.plugins.identity.load_source_only``) и сканирует его на классы-
подклассы ``Provider`` и функции с ``@action``, определённые непосредственно в
этом модуле. Импортированные по ссылке имена (например ``from urm_worker.plugins
import DirectoryProvider``) отфильтровываются по ``__module__``, иначе базовый
класс сам попал бы в манифест как провайдер.

Ломающийся плагин не проглатывается: ошибка импорта оборачивается в
``PluginLoadError`` с именем пакета, а не молча пропускается.

``@action`` — единственный источник правды о наборе действий: загрузчик сверяет
объединение ``capabilities().actions`` провайдеров модуля с именами ``@action``
и при расхождении поднимает ``PluginLoadError`` с пакетом и симметричной
разностью — молча разошедшийся манифест не собирается.

Исполняемая идентичность (``content_digest``/``distribution_version``) живёт в
``urm_worker.plugins.identity`` и замораживается здесь, в единственном реестре
процесса. На каждый пакет: корень и дайджест файлов → импорт исходником →
сверка байтов до/после. Уже импортированный без наблюдавшейся идентичности
пакет отвергается всегда: равенство байт-кода функций не доказывает, что
значения глобалов/ресурсов загружены из текущих файлов. Перед возвратом любого
действия ``find_action`` вызывает ``guard_identity``: пакет-владелец действия
обязан иметь замороженную идентичность (нет её — отказ), а текущие байты —
совпадать с замороженными. Поэтому изменённый или подменённый пакет не даёт
вызвать обработчик до перезапуска воркера; автоматической перезагрузки,
исполнения изменённого кода или подмены ``ActionSpec`` нет.
"""

from __future__ import annotations

import asyncio
import importlib
import inspect
import sys
from dataclasses import dataclass, replace
from hashlib import sha256
from importlib.metadata import EntryPoint, entry_points
from pathlib import Path
from types import ModuleType
from unicodedata import category

from urm_worker.plugins import identity
from urm_worker.plugins.actions import ActionSpec, action_spec
from urm_worker.plugins.capabilities import Provider
from urm_worker.plugins.identity import (
    PackageIdentity,
    PluginIdentityDirtyError,
    PluginIdentityError,
    is_content_digest,
)
from urm_worker.plugins.manifest import Manifest, PluginManifest
from urm_worker.plugins.resources import (
    ResourceError,
    ResourceProviderSpec,
    validate_resource_actions,
    validate_resource_provider,
)
from urm_worker.run_contract import MAX_STEP_LOG_SOURCE_CHARS
from urm_worker.template_contract import ActionExecutable, ActionPin

PLUGIN_GROUP = "urm.plugins"
PLUGIN_DIRECTORY = Path("/opt/urm/plugins")


class PluginLoadError(RuntimeError):
    """Точка входа группы ``urm.plugins`` не загрузилась.

    ``package`` и ``divergence`` заполнены, когда причина — расхождение
    ``capabilities().actions`` провайдера с ``@action`` его модуля; при ошибке
    импорта они ``None``.
    """

    def __init__(
        self,
        message: str,
        *,
        package: str | None = None,
        divergence: frozenset[str] | None = None,
    ) -> None:
        super().__init__(message)
        self.package = package
        self.divergence = divergence


#: Единственный реестр замороженной идентичности процесса: имя пакета манифеста
#: → идентичность. Никакого второго реестра/движка версий.
_IDENTITIES: dict[str, PackageIdentity] = {}
#: Корень пакета → имя его идентичности: guard находит владельца по каталогу
#: обработчика, не полагаясь на совпадение ``__name__`` (монтирование даёт
#: синтетическое имя модуля).
_ROOTS: dict[Path, str] = {}


def configure_plugin_directory(directory: Path) -> None:
    """Set the mounted plugin directory from ``WorkerConfig``."""
    if directory != PLUGIN_DIRECTORY:
        globals()["PLUGIN_DIRECTORY"] = directory


def find_action(name: str, *, expected: ActionExecutable | None = None) -> ActionSpec:
    """``ActionSpec`` с именем ``name`` из любого установленного плагина.

    Проверяет замороженную идентичность пакета-владельца (без пересканирования
    остальных плагинов) и соответствие закреплённой схеме."""
    manifest = load_manifest()
    for spec in manifest.actions:
        if spec.name != name:
            continue
        owning = _owning_identity(spec)
        if owning is None:
            message = (
                f"действие {spec.name!r}: пакет-владелец не имеет замороженной "
                "идентичности; исполнение отвергнуто"
            )
            raise PluginLoadError(message)
        _verify_package_identity(owning)
        if expected is not None and (
            expected.name != name
            or expected.package != owning.pack
            or expected.content_digest != owning.digest
            or expected.inputs_schema != spec.inputs.model_json_schema()
            or expected.outputs_schema != spec.outputs.model_json_schema()
            or expected.form_check != spec.form_check
            or (
                isinstance(expected, ActionPin)
                and spec.undo != (expected.undo.name if expected.undo else None)
            )
        ):
            raise PluginLoadError(
                "Код или схема действия отличаются от опубликованной версии процесса."
            )
        return spec
    message = f"действие {name!r} не найдено ни в одном установленном плагине"
    raise LookupError(message)


async def find_action_async(name: str, *, expected: ActionExecutable | None = None) -> ActionSpec:
    """Verify plugin identity off the asyncio event loop before returning ``ActionSpec``."""
    return await asyncio.to_thread(find_action, name, expected=expected)


@dataclass(frozen=True)
class ResourceProviderPin:
    """Accepted identity for local selection; transport and receipts keep their owners."""

    package: str
    kind: str
    content_digest: str
    resource_spec: ResourceProviderSpec | None = None


def select_resource_provider(pin: ResourceProviderPin) -> type[Provider]:
    """Select an accepted resource provider before config validation or provider I/O.

    Missing or ambiguous capability is unsupported; changed executable bytes or
    an accepted descriptor mismatch is identity_mismatch. Action and membership
    owners retain their own input, output and effect checks.
    """
    try:
        manifest = load_manifest()
        guard_identity(manifest)
    except PluginLoadError:
        raise ResourceError("identity_mismatch") from None
    plugins = [plugin for plugin in manifest.plugins if plugin.package == pin.package]
    if len(plugins) != 1:
        raise ResourceError("unsupported")
    plugin = plugins[0]
    providers = [provider for provider in plugin.providers if provider.kind == pin.kind]
    if len(providers) != 1 or providers[0].resources is None:
        raise ResourceError("unsupported")
    provider = providers[0]
    if (
        not is_content_digest(pin.content_digest)
        or plugin.content_digest != pin.content_digest
        or (pin.resource_spec is not None and provider.resources != pin.resource_spec)
    ):
        raise ResourceError("identity_mismatch")
    return provider


def guard_identity(manifest: Manifest) -> None:
    """Пакет-владелец каждого действия обязан иметь целую замороженную
    идентичность.

    Нет замороженной идентичности у пакета-владельца — заглушка или пакет вне
    реестра: это отказ, а не молчаливое «нечего проверять». Иначе ``find_action``
    вернул бы обработчик, чьи файлы не покрыты дайджестом. Текущие байты
    каждого замороженного пакета манифеста сверяются с замороженными; любое
    расхождение — ``PluginLoadError`` до побочного эффекта."""
    checked: set[tuple[Path, str]] = set()
    for provider in manifest.providers:
        if provider.resources is not None:
            package = _module_identity(provider.__module__)
            if package is None:
                raise PluginLoadError("resource provider has no frozen package identity")
            _verify_package_identity(package)
            checked.add((package.root, package.entry_module))
    for spec in manifest.actions:
        package = _owning_identity(spec)
        if package is None:
            message = (
                f"действие {spec.name!r}: пакет-владелец не имеет замороженной "
                "идентичности; исполнение отвергнуто"
            )
            raise PluginLoadError(message)
        key = (package.root, package.entry_module)
        if key in checked:
            continue
        checked.add(key)
        _verify_package_identity(package)


def _verify_package_identity(package: PackageIdentity) -> None:
    try:
        identity.verify_frozen(package)
    except PluginIdentityDirtyError as error:
        raise PluginLoadError(str(error)) from error


def _owning_identity(spec: ActionSpec) -> PackageIdentity | None:
    """Идентичность пакета обработчика ``spec`` по каталогу его модуля."""
    return _module_identity(spec.handler.__module__)


def _module_identity(module_name: str) -> PackageIdentity | None:
    module = sys.modules.get(module_name)
    if module is None:
        return None
    root = _module_root(module)
    if root is None:
        return None
    return max(
        (
            package
            for package in _IDENTITIES.values()
            if root.is_relative_to(package.root)
            and (module_name == package.value or module_name.startswith(f"{package.value}."))
        ),
        key=lambda package: len(package.value),
        default=None,
    )


def _module_root(module: object) -> Path | None:
    """Каталог пакета модуля: ``__path__`` для пакета, иначе родитель
    ``__file__``. Модуль без файла (заглушка в памяти) корня не имеет."""
    path = getattr(module, "__path__", None)
    if path:
        return Path(next(iter(path))).resolve()
    module_file = getattr(module, "__file__", None)
    if isinstance(module_file, str):
        return Path(module_file).resolve().parent
    return None


def _defined_in(module: object, obj: object) -> bool:
    owner = getattr(obj, "__module__", "")
    name = getattr(module, "__name__", "")
    return owner == name or (bool(name) and owner.startswith(f"{name}."))


def _load_one(entry_point: EntryPoint) -> PluginManifest:
    try:
        module = _import_with_identity(entry_point)
    except PluginIdentityError as error:
        message = f"плагин {entry_point.name!r} ({entry_point.value}) не загрузился: {error}"
        raise PluginLoadError(message) from error
    except Exception as error:
        message = f"плагин {entry_point.name!r} ({entry_point.value}) не загрузился: {error}"
        raise PluginLoadError(message) from error
    return _inspect_plugin(entry_point.name, module)


def _import_with_identity(entry_point: EntryPoint) -> ModuleType:
    """Импортировать модуль точки входа, заморозив его идентичность.

    Повторный вызов для уже замороженного модуля возвращает прежний модуль.
    Пакет, чей корень уже заморожен другой точкой входа (подмодуль того же
    пакета), берёт тот же дайджест и корень, но собственное имя пакета
    манифеста; импортируется исходником. Любой модуль, уже импортированный без
    наблюдавшейся идентичности, отвергается."""
    top = identity.top_package(entry_point.value)
    root = identity.package_root(top)
    entry_module = identity.entry_module(entry_point.value, root)
    frozen = _IDENTITIES.get(_ROOTS.get(root, ""))
    if frozen is not None:
        _verify_package_identity(frozen)
        existing = _IDENTITIES.get(entry_point.name)
        if existing is not None and existing.root == root and existing.value == entry_point.value:
            return importlib.import_module(entry_point.value)
        digest = (
            frozen.digest
            if entry_module == frozen.entry_module
            else identity.digest_tree(root, entry_module=entry_module)
        )
        module = importlib.import_module(entry_point.value)
        if (
            entry_module != frozen.entry_module
            and identity.digest_tree(root, entry_module=entry_module) != digest
        ):
            message = "пакет плагина изменился во время импорта"
            raise PluginIdentityError(message)
        _freeze(
            PackageIdentity(
                pack=entry_point.name,
                value=entry_point.value,
                root=root,
                digest=digest,
                distribution_version=identity.distribution_version(entry_point),
                entry_module=entry_module,
            )
        )
        return module
    digest = identity.digest_tree(root, entry_module=entry_module)
    module = identity.load_source_only(entry_point.value, root)
    if identity.digest_tree(root, entry_module=entry_module) != digest:
        message = "пакет плагина изменился во время импорта"
        raise PluginIdentityError(message)
    _freeze(
        PackageIdentity(
            pack=entry_point.name,
            value=entry_point.value,
            root=root,
            digest=digest,
            distribution_version=identity.distribution_version(entry_point),
            entry_module=entry_module,
        )
    )
    return module


def _freeze(package: PackageIdentity) -> None:
    previous = _IDENTITIES.get(package.pack)
    if previous is not None and (previous.root != package.root or previous.value != package.value):
        raise PluginIdentityError("местоположение пакета изменилось; требуется перезапуск воркера")
    _IDENTITIES[package.pack] = package
    _ROOTS[package.root] = package.pack


def _inspect_plugin(package: str, module: object) -> PluginManifest:
    """One schema/validation path for installed and operator-mounted packages."""
    providers = tuple(
        obj
        for _, obj in inspect.getmembers(module, inspect.isclass)
        if issubclass(obj, Provider) and obj is not Provider and _defined_in(module, obj)
    )
    actions = tuple(
        spec
        for _, obj in inspect.getmembers(module, inspect.isfunction)
        if _defined_in(module, obj) and (spec := action_spec(obj)) is not None
    )

    declared = {spec.name for spec in actions}
    capability_actions: set[str] = set()
    action_providers: dict[str, list[str]] = {}
    for provider in providers:
        try:
            validate_resource_provider(provider)
        except ValueError:
            raise PluginLoadError("invalid provider resource facet") from None
        if (
            not provider.kind.strip()
            or len(provider.kind) > MAX_STEP_LOG_SOURCE_CHARS
            or any(category(char) == "Cc" for char in provider.kind)
        ):
            raise PluginLoadError(
                "kind провайдера должен быть непустым идентификатором до 128 символов "
                "без управляющих знаков"
            )
        provider_actions = set(provider().capabilities().actions)
        capability_actions |= provider_actions
        for name in provider_actions:
            action_providers.setdefault(name, []).append(provider.kind)
    if providers and capability_actions != declared:
        divergence = capability_actions ^ declared
        message = (
            f"плагин {package!r}: capabilities() провайдеров модуля "
            f"расходятся с @action; симметричная разность: {sorted(divergence)}"
        )
        raise PluginLoadError(
            message,
            package=package,
            divergence=frozenset(divergence),
        )

    actions = tuple(
        replace(spec, provider=owners[0])
        if len(owners := action_providers.get(spec.name, [])) == 1
        else spec
        for spec in actions
    )
    frozen = _IDENTITIES.get(package)
    if frozen is None:
        message = f"плагин {package!r}: идентичность не заморожена"
        raise PluginLoadError(message)
    return PluginManifest(
        package=package,
        providers=providers,
        actions=actions,
        content_digest=frozen.digest,
        distribution_version=frozen.distribution_version,
    )


def _mounted_plugins(directory: Path) -> tuple[PluginManifest, ...]:
    """Trusted Python packages; imports are stable until worker restart.

    The operator mounts packages read-only. This is not a sandbox or a portal
    code-upload endpoint. A malformed package prevents startup/registration.
    """
    if not directory.exists():
        return ()
    if not directory.is_dir():
        raise PluginLoadError("каталог монтируемых плагинов не является директорией")
    plugins = []
    for path in sorted(directory.iterdir()):
        if path.name.startswith(".") or path.name == "__pycache__":
            continue
        if (
            not path.is_dir()
            or not path.name.isidentifier()
            or not (path / "__init__.py").is_file()
        ):
            raise PluginLoadError("монтируемый плагин должен быть Python-пакетом с __init__.py")
        plugins.append(_load_mounted(path))
    return tuple(plugins)


def _load_mounted(path: Path) -> PluginManifest:
    """Импортировать смонтированный пакет с замороженной идентичностью.

    ``distribution_version`` здесь всегда ``None``, а ``content_digest`` — тот
    же детерминированный отпечаток дерева. Имя пакета манифеста — ``mounted.<name>``
    (стабильно между запусками), имя модуля — синтетическое, чтобы два разных
    корня с одинаковым базовым именем не столкнулись."""
    package = f"mounted.{path.name}"
    try:
        root = identity.package_root_dir(path.resolve())
    except PluginIdentityError as error:
        raise PluginLoadError(str(error)) from error
    frozen_pack = _ROOTS.get(root)
    if frozen_pack is not None:
        return _inspect_plugin(package, sys.modules[_IDENTITIES[frozen_pack].value])
    digest = identity.digest_tree(root)
    module_name = _module_name_for(path, root)
    try:
        module = _import_mounted(module_name, root)
    except PluginIdentityError:
        raise PluginLoadError(
            "монтируемый плагин не импортируется; регистрация остановлена"
        ) from None
    if identity.digest_tree(root) != digest:
        raise PluginLoadError("монтируемый плагин изменился во время импорта")
    _freeze(
        PackageIdentity(
            pack=package,
            value=module_name,
            root=root,
            digest=digest,
            distribution_version=None,
            entry_module="__init__.py",
        )
    )
    return _inspect_plugin(package, module)


def _module_name_for(path: Path, root: Path) -> str:
    digest16 = sha256(str(root).encode()).hexdigest()[:16]
    return f"urm_mounted_{digest16}_{path.name}"


def _import_mounted(module_name: str, root: Path) -> ModuleType:
    """Импорт смонтированного пакета исходником, без записи ``__pycache__``."""
    return identity.load_source_only(module_name, root)


def load_manifest() -> Manifest:
    """Обнаружить все точки входа группы ``urm.plugins`` и собрать манифест."""
    discovered = tuple(entry_points(group=PLUGIN_GROUP))
    plugins = tuple(_load_one(entry_point) for entry_point in discovered) + _mounted_plugins(
        PLUGIN_DIRECTORY
    )

    action_owners: dict[str, list[str]] = {}
    provider_owners: dict[str, list[str]] = {}
    for plugin in plugins:
        for spec in plugin.actions:
            action_owners.setdefault(spec.name, []).append(plugin.package)
        for provider in plugin.providers:
            provider_owners.setdefault(provider.kind, []).append(plugin.package)
    collisions = {
        "действия": {
            name: packages for name, packages in action_owners.items() if len(packages) > 1
        },
        "провайдеры": {
            name: packages for name, packages in provider_owners.items() if len(packages) > 1
        },
    }
    if any(collisions.values()):
        detail = "; ".join(
            f"{category} {name}: {', '.join(sorted(packages))}"
            for category, owners in collisions.items()
            for name, packages in sorted(owners.items())
        )
        raise PluginLoadError(f"имя объявлено несколькими плагинами — {detail}")

    manifest = Manifest(plugins=plugins)
    try:
        validate_resource_actions(manifest)
    except ValueError:
        raise PluginLoadError("invalid resource operation action mapping") from None
    return manifest
