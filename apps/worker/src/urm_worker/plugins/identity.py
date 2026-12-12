"""Исполняемая идентичность пакета плагина.

Одна ответственность: вычислить ``content_digest`` установленного топ-левел
Python-пакета плагина, импортировать его исходником (никогда байт-кодом) и
заморозить идентичность, чтобы ``find_action`` не отдал обработчик поверх
изменённых на диске байтов.

Дайджест — SHA256 по отсортированным относительным POSIX-путям и байтам
файлов дерева пакета. Категория файла (``путь``) и содержимое дополняются до
общей длины 8-байтовым big-endian префиксом, поэтому разные разбивки
путь/содержимое не дают одну строку. Абсолютный путь, имя корня монтирования,
``mtime`` и ``version`` дистрибутива дайджест не меняют; ``__pycache__``,
``*.pyc``/``*.pyo`` не покрываются; симлинк и нерегулярный
или нечитаемый файл отвергают дайджест, а не пропускаются. Пакет-владелец
ресурсов включён целиком. Пустое дерево отвергается — дайджеста «ничего» нет.

Импорт идёт только исходником: ``_SourceOnlyLoader`` компилирует
``get_data(path)`` и никогда не читает/не пишет ``__pycache__``. Поэтому
устаревший ``*.pyc`` при совпавших ``mtime``/размере не может подменить
исполненные байты, и операторские read-only файлы не трогаются ни удалением,
ни записью. Source-only finder остаётся для вложенных и ленивых импортов
этого пакета; импорт сторонних зависимостей не меняется.

Версия дистрибутива — ``distribution_version`` из ``EntryPoint.dist.version``
(``None`` для смонтированного пакета): отображаемая метадата, не пин.

Идентичность замораживается при первом импорте и принадлежит реестру
(``loader.py``). Модуль, уже импортированный без наблюдавшейся идентичности,
отвергается всегда — равенство байт-кода функций не доказывает, что значения
глобалов/ресурсов загружены из текущих файлов. Перед возвратом любого действия
``find_action`` (``loader.py``: ``guard_identity``) сверяет текущие байты
пакета с замороженными и падает закрыто до перезапуска воркера. Это не
песочница и не гарантия среды исполнения: плагины доверены оператору.
"""

from __future__ import annotations

import importlib.util
import sys
from _hashlib import HASH
from collections.abc import Sequence
from dataclasses import dataclass
from hashlib import sha256
from importlib.machinery import ModuleSpec, SourceFileLoader
from importlib.metadata import EntryPoint
from pathlib import Path
from types import CodeType, ModuleType
from typing import Final
from unicodedata import category

_DIGEST_PREFIX: Final = "sha256:"
_EXCLUDED_SUFFIXES: Final = (".pyc", ".pyo")
_HEX_DIGITS: Final = frozenset("0123456789abcdef")
_HEX_DIGEST_LENGTH: Final = sha256().digest_size * 2
_MAX_VERSION_CHARS: Final = 128
_HASH_CHUNK_BYTES: Final = 64 * 1024
_PACKAGE_SOURCE: Final = "__init__.py"


class PluginIdentityError(Exception):
    """Исполняемая идентичность не установлена честно: нерегулярный, нечитаемый
    или выводящий наружу файл, пустое дерево, отсутствие исходника/пакета,
    мутация во время импорта либо уже импортированный без наблюдавшейся
    идентичности пакет. Текст называет только категорию, не содержимое
    приватного плагина/фикстуры."""


class PluginIdentityDirtyError(PluginIdentityError):
    """Текущие байты пакета разошлись с замороженной идентичностью. Исполнение
    запрещено до перезапуска воркера; ``loader`` переводит это в
    ``PluginLoadError``, называя пакет."""


def is_content_digest(value: str) -> bool:
    """Тело ``content_digest`` — ровно ``sha256:`` и 64 строчные hex-цифры."""
    if not value.startswith(_DIGEST_PREFIX):
        return False
    hex_part = value[len(_DIGEST_PREFIX) :]
    return len(hex_part) == _HEX_DIGEST_LENGTH and all(char in _HEX_DIGITS for char in hex_part)


@dataclass(frozen=True)
class PackageIdentity:
    """Замороженная идентичность одного пакета плагина."""

    pack: str
    value: str
    root: Path
    entry_module: str
    digest: str
    distribution_version: str | None


def top_package(value: str) -> str:
    """Топ-левел-имя пакета из значения точки входа (dotted-путь без ``:``)."""
    top = value.partition(".")[0]
    if not top or not top.isidentifier():
        message = "значение точки входа не задаёт Python-пакет"
        raise PluginIdentityError(message)
    return top


def package_root(top: str) -> Path:
    """Корень топ-левел-пакета ``top`` — без импорта самого пакета.

    ``find_spec`` берётся по **топ-левел** имени: разрешение подмодуля
    исполнило бы пакет до хеширования. Симлинки и нерегулярные элементы
    отвергаются: смена цели ссылки не должна обходить проверку байтов."""
    try:
        spec = importlib.util.find_spec(top)
    except (ImportError, AttributeError, ValueError) as error:
        message = "пакет плагина не найден"
        raise PluginIdentityError(message) from error
    if spec is None or not spec.submodule_search_locations:
        message = "точка входа не указывает на Python-пакет"
        raise PluginIdentityError(message)
    return package_root_dir(Path(next(iter(spec.submodule_search_locations))).resolve())


def package_root_dir(root: Path) -> Path:
    """Проверить известный корень пакета (точка входа или монтирование).

    Выход симлинка наружу и нерегулярный элемент (FIFO, сокет, устройство)
    отвергаются; каталог ``__pycache__`` пропускается и в дерево не входит."""
    if not root.is_dir():
        message = "каталог пакета плагина не найден"
        raise PluginIdentityError(message)
    for path in root.rglob("*"):
        if "__pycache__" in path.relative_to(root).parts or path.name.endswith(_EXCLUDED_SUFFIXES):
            continue
        if path.is_symlink():
            raise PluginIdentityError("симлинки внутри пакета плагина не поддерживаются")
        if not path.is_file() and not path.is_dir():
            message = "элемент плагина не является файлом или каталогом"
            raise PluginIdentityError(message)
    return root


def entry_module(value: str, root: Path) -> str:
    """Relative source selected by an entry point; the binding is code identity."""
    top = top_package(value)
    relative = value.removeprefix(top).lstrip(".").replace(".", "/")
    candidates = (
        (Path(_PACKAGE_SOURCE),)
        if not relative
        else (Path(f"{relative}.py"), Path(relative) / _PACKAGE_SOURCE)
    )
    for candidate in candidates:
        if (root / candidate).is_file():
            return candidate.as_posix()
    raise PluginIdentityError("исходник точки входа не найден в пакете")


def digest_tree(root: Path, *, entry_module: str = _PACKAGE_SOURCE) -> str:
    """Детерминированный дайджест дерева ``root`` по текущим файлам.

    Пустое дерево (одни ``__pycache__`` или ничего) — отказ: пустой установки
    без идентичности не бывает, и ``find_action`` обязан падать, а не отдавать
    действие поверх «ничего»."""
    root = package_root_dir(root.resolve())
    files: list[tuple[str, Path]] = []
    for path in root.rglob("*"):
        if path.is_dir():
            continue
        relative = path.relative_to(root)
        if "__pycache__" in relative.parts or path.name.endswith(_EXCLUDED_SUFFIXES):
            continue
        if not path.is_file():
            message = "файл плагина не читается"
            raise PluginIdentityError(message)
        files.append((relative.as_posix(), path))
    if not files:
        message = "дерево пакета плагина пусто: идентичность не выдумывается"
        raise PluginIdentityError(message)
    hasher = sha256()
    binding = entry_module.encode("utf-8")
    hasher.update(len(binding).to_bytes(8, "big"))
    hasher.update(binding)
    for filename, file_path in sorted(files):
        path_bytes = filename.encode("utf-8")
        hasher.update(len(path_bytes).to_bytes(8, "big"))
        hasher.update(path_bytes)
        _hash_file(hasher, file_path)
    return f"{_DIGEST_PREFIX}{hasher.hexdigest()}"


def _hash_file(hasher: HASH, file_path: Path) -> None:
    """Hash one sized file, rejecting unreadable or concurrently resized data."""
    try:
        size = file_path.stat().st_size
        hasher.update(size.to_bytes(8, "big"))
        consumed = 0
        with file_path.open("rb") as stream:
            while chunk := stream.read(_HASH_CHUNK_BYTES):
                consumed += len(chunk)
                hasher.update(chunk)
        if consumed != size:
            raise PluginIdentityError("файл плагина изменился во время вычисления отпечатка")
    except OSError as error:
        raise PluginIdentityError("файл плагина не читается") from error


def distribution_version(ep: EntryPoint) -> str | None:
    """``EntryPoint.dist.version`` или ``None`` (монтирование, нет версии).

    Строка проверяется на непечатные/управляющие знаки и длину до 128 — тот же
    предикат, что в API-``CHECK``; это метадата, не идентичность."""
    dist = getattr(ep, "dist", None)
    version = dist.version if dist is not None else None
    if version is None:
        return None
    message = "версия дистрибутива не является непустой печатной строкой до 128 символов"
    if (
        not isinstance(version, str)
        or not version.strip()
        or len(version) > _MAX_VERSION_CHARS
        or any(category(char) == "Cc" for char in version)
    ):
        raise PluginIdentityError(message)
    return version


class _SourceOnlyLoader(SourceFileLoader):
    """``SourceFileLoader``, всегда компилирующий исходник и не трогающий pyc.

    ``get_code`` читает байты через ``get_data(self.path)`` и компилирует их;
    ``get_data`` у ``SourceFileLoader`` читает ровно файл, без ``.pyc``.
    Обычный путь чтения/записи bytecode cache не вызывается."""

    def __init__(self, name: str, path: str, package: PackageIdentity) -> None:
        super().__init__(name, path)
        self._package = package

    def get_code(self, _fullname: str) -> CodeType:
        verify_frozen(self._package)
        source = self.get_data(self.path)
        verify_frozen(self._package)
        return compile(source, self.path, "exec", dont_inherit=True)


class _SourceOnlyFinder:
    """Meta-path finder: подмодули под ``roots`` импортируются исходником.

    Остаётся в процессе, чтобы не только пакет-модуль, но и
    его ленивые/вложенные импорты шли через ``_SourceOnlyLoader`` и не читали
    файловый ``.pyc``. Обрабатывает только модули, чей поиск начинается с
    каталога под одним из ``roots``; остальные уступает обычному механизму."""

    def __init__(self, value: str, root: Path) -> None:
        self._top = top_package(value)
        self._root = root.resolve()
        selected = entry_module(value, self._root)
        self._package = PackageIdentity(
            pack=self._top,
            value=value,
            root=self._root,
            entry_module=selected,
            digest=digest_tree(self._root, entry_module=selected),
            distribution_version=None,
        )

    def find_spec(
        self,
        fullname: str,
        path: Sequence[str] | None = None,
        _target: ModuleType | None = None,
    ) -> ModuleSpec | None:
        candidate = self._candidate(fullname, path)
        if candidate is None:
            return None
        return importlib.util.spec_from_file_location(
            fullname,
            candidate,
            loader=_SourceOnlyLoader(fullname, str(candidate), self._package),
        )

    def _candidate(self, fullname: str, path: object) -> Path | None:
        if fullname == self._top:
            return self._root / _PACKAGE_SOURCE
        if not isinstance(path, (list, tuple)):
            return None
        leaf = fullname.rpartition(".")[2]
        for entry in path:
            base = Path(str(entry))
            if not base.resolve().is_relative_to(self._root):
                continue
            for candidate in (base / f"{leaf}.py", base / leaf / _PACKAGE_SOURCE):
                if candidate.is_file():
                    return candidate
        return None


def load_source_only(value: str, root: Path) -> ModuleType:
    """Импортировать модуль ``value`` из исходников под ``root``.

    Только этот пакет и его подмодули используют source-only loader.
    Finder остаётся для ленивых импортов; зависимости импортируются обычно."""
    top = top_package(value)
    if any(name == top or name.startswith(f"{top}.") for name in sys.modules):
        message = "модуль плагина уже импортирован без наблюдавшейся идентичности"
        raise PluginIdentityError(message)
    finder = _SourceOnlyFinder(value, root)
    sys.meta_path.insert(0, finder)
    try:
        module = importlib.import_module(value)
    except Exception:
        for name in tuple(sys.modules):
            if name == top or name.startswith(f"{top}."):
                del sys.modules[name]
        sys.meta_path.remove(finder)
        raise PluginIdentityError("пакет плагина не импортируется") from None
    return module


def verify_frozen(package: PackageIdentity) -> None:
    """Текущие байты пакета равны замороженным.

    ``PluginIdentityDirtyError`` при расхождении/удалении/опустошении: изменённый
    после импорта пакет до перезапуска воркера не исполняется."""
    try:
        current = digest_tree(package.root, entry_module=package.entry_module)
    except PluginIdentityError as error:
        raise PluginIdentityDirtyError(
            "пакет плагина изменился после импорта; требуется перезапуск воркера"
        ) from error
    if current != package.digest:
        message = "пакет плагина изменился после импорта; требуется перезапуск воркера"
        raise PluginIdentityDirtyError(message)
