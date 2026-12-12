"""Выражения графа: один язык Jinja2 в песочнице и фильтры продукта.

Выражения вычисляются только в worker'е — и при подстановке входов действия, и
при предпросмотре из редактора: две реализации одного языка разошлись бы в
поведении, а пользователь увидел бы в предпросмотре не то, что исполнится
(``docs/ru/workflows.md``, решение D-3). Песочница запрещает доступ к атрибутам
вида ``__class__``: шаблон задаёт пользователь, а не доверенный код.
"""

from __future__ import annotations

import datetime
import hashlib
import re
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from typing import cast

from jinja2 import StrictUndefined, TemplateSyntaxError, Undefined, nodes
from jinja2.sandbox import SandboxedEnvironment

#: Версия движка выражений, которая попадает в снимок запуска. Меняется, когда
#: меняются фильтры, типизация прямой подстановки или строгость предиката ветки:
#: снимок фиксирует, каким движком считался конкретный прогон, и правка набора
#: не переписывает уже идущий запуск.
EXPRESSION_ENGINE_VERSION = "sandboxed-jinja2-typed-filters-v1"

#: Фильтры продукта — тот набор, о котором знает редактор выражений. Порядок
#: имён здесь задаёт и порядок регистрации в окружении.
PRODUCT_FILTERS: tuple[str, ...] = ("translit", "lower", "slug", "unique_suffix", "date")
_STEP_FIELD_PATH_LENGTH = 3


class FieldSandbox(SandboxedEnvironment):
    """JSON mappings expose declared fields, never Python methods.

    Dot and item access use one rule in every namespace. Missing keys remain
    undefined, with no dictionary-attribute fallback. Single-underscore fields
    are legal form identifiers; dunder access remains blocked.
    """

    def getattr(self, obj: object, attribute: str) -> object:
        if isinstance(obj, Mapping):
            return self.getitem(obj, attribute)
        return cast(object, super().getattr(obj, attribute))

    def getitem(self, obj: object, argument: object) -> object:
        if isinstance(obj, Mapping):
            if isinstance(argument, str) and argument.startswith("__"):
                return self.unsafe_undefined(obj, argument)
            try:
                return cast(object, obj[argument])
            except (KeyError, TypeError):
                # Missing or unhashable field reads are undefined, not methods.
                return self.undefined(obj=obj, name=argument if isinstance(argument, str) else None)
        return cast(object, super().getitem(obj, argument))


#: Таблица транслитерации кириллицы: верхний регистр выводится из нижнего, чтобы
#: пары не разъезжались. ``ъ`` и ``ь`` собственного звука не имеют и опускаются —
#: иначе slug получал бы лишний дефис.
_TRANSLIT_LOWER: dict[str, str] = {
    "а": "a",
    "б": "b",
    "в": "v",
    "г": "g",
    "д": "d",
    "е": "e",
    "ё": "e",
    "ж": "zh",
    "з": "z",
    "и": "i",
    "й": "y",
    "к": "k",
    "л": "l",
    "м": "m",
    "н": "n",
    "о": "o",
    "п": "p",
    "р": "r",
    "с": "s",
    "т": "t",
    "у": "u",
    "ф": "f",
    "х": "kh",
    "ц": "ts",
    "ч": "ch",
    "ш": "sh",
    "щ": "shch",
    "ъ": "",
    "ы": "y",
    "ь": "",
    "э": "e",
    "ю": "yu",
    "я": "ya",
}
_TRANSLIT: dict[str, str] = {
    **_TRANSLIT_LOWER,
    **{letter.upper(): latin.capitalize() for letter, latin in _TRANSLIT_LOWER.items()},
}


def translit(value: object) -> str:
    """Перевести кириллицу в латиницу для имён учётных записей и адресов.

    Нестроковое значение сначала приводится к строке: шаблон может подставить
    число или дату, и фильтр не должен на этом падать.
    """
    return "".join(_TRANSLIT.get(character, character) for character in str(value))


def lower(value: object) -> str:
    """Привести значение к нижнему регистру для сравнения имён и адресов."""
    return str(value).lower()


def slug(value: object) -> str:
    """Собрать пригодный для идентификатора слаг: латиница, цифры, дефисы.

    Транслитерация идёт первой, поэтому ``Привет, мир!`` становится
    ``privet-mir``, а не теряет кириллицу.
    """
    return re.sub(r"[^a-z0-9]+", "-", translit(value).lower()).strip("-")


def date(value: object, fmt: str = "%Y-%m-%d") -> str:
    """Отформатировать дату, ``datetime`` или ISO-строку.

    Строки формата не разбираются: контекст уже даёт типизированные значения, а
    ISO-строка — единственная форма, в которой дата пересекает JSON API.
    """
    if isinstance(value, datetime.date):
        return value.strftime(fmt)
    if isinstance(value, str):
        return datetime.datetime.fromisoformat(value).strftime(fmt)
    message = f"фильтр date: ожидалась дата или ISO-строка, получено {type(value).__name__}"
    raise ValueError(message)


def build_environment(*, salt: str) -> SandboxedEnvironment:
    """Создать окружение выражений с песочницей и фильтрами продукта.

    ``salt`` — идентификатор прогона воркфлоу: от него зависит
    ``unique_suffix``, поэтому два прогона одного шаблона получают разные
    суффиксы, а повторный разбор того же прогона (ретрай) — тот же. Иначе
    ретрай создал бы вторую учётную запись с тем же адресом.
    """
    environment = FieldSandbox(undefined=StrictUndefined, autoescape=False)

    def unique_suffix(value: object, length: int = 6) -> str:
        """Детерминированный суффикс от ``salt`` и значения.

        Одинаковые вход и прогон дают одинаковый суффикс на любой машине —
        это и делает повторное исполнение идемпотентным.
        """
        digest = hashlib.sha256(f"{salt}:{value}".encode()).hexdigest()
        return digest[:length]

    implementations: dict[str, Callable[..., str]] = {
        "translit": translit,
        "lower": lower,
        "slug": slug,
        "unique_suffix": unique_suffix,
        "date": date,
    }
    for name in PRODUCT_FILTERS:
        environment.filters[name] = implementations[name]
    return environment


def compile_expression(env: SandboxedEnvironment, expr: str) -> Callable[..., object]:
    """Скомпилировать выражение-условие в вызываемый объект.

    Общий вход для действия, условия и предпросмотра редактора: и там и там
    выражение проходит один и тот же разбор Jinja2.
    """
    return env.compile_expression(expr, undefined_to_none=False)


def variable_references(text: str, namespace: str, *, expression: bool = False) -> set[str] | None:
    """Static variable reads, or None for whole-object/dynamic access (fail closed)."""
    try:
        tree = build_environment(salt="validation").parse(
            "{{ " + text + " }}" if expression else text
        )
    except TemplateSyntaxError:
        return None  # Invalid user expressions fail intake without exposing their text.
    if any(_uses_namespace(call.node, namespace) for call in tree.find_all(nodes.Call)):
        return None
    return _field_references(tree, namespace)


def _uses_namespace(node: nodes.Node, namespace: str) -> bool:
    return any(name.name == namespace for name in node.find_all(nodes.Name))


def _static_field_name(node: nodes.Getattr | nodes.Getitem) -> str | None:
    if isinstance(node, nodes.Getattr):
        return node.attr
    if isinstance(node.arg, nodes.Const) and isinstance(node.arg.value, str):
        return node.arg.value
    return None


@dataclass(frozen=True)
class StepReferences:
    """Static output paths and the runtime's native/direct substitution shape."""

    paths: frozenset[tuple[str, ...]]
    native: bool
    direct: tuple[str, ...] | None


def step_references(text: str, *, expression: bool = False) -> StepReferences:
    """Extract real Jinja reads, never quoted text or comments masquerading as reads.

    Dynamic keys, whole namespaces, aliasing and calls involving ``steps`` cannot
    be classified against publication schemas and therefore fail new intake.
    This analysis does not change rendering or the historical engine fingerprint.
    """
    return _namespace_references(text, "steps", expression=expression)


def answer_references(text: str, *, expression: bool = False) -> StepReferences:
    return _namespace_references(text, "answer", expression=expression)


def _namespace_references(text: str, namespace: str, *, expression: bool) -> StepReferences:
    try:
        tree = build_environment(salt="validation").parse(
            "{{ " + text + " }}" if expression else text
        )
    except TemplateSyntaxError:
        raise ValueError("steps_reference: invalid expression syntax") from None
    paths: set[tuple[str, ...]] = set()
    _collect_step_paths(tree, paths, namespace)
    native_match = None if expression else _native_expression(text)
    native = native_match is not None
    direct = None
    if native_match is not None:
        # Native rendering evaluates this exact bare payload, not the template
        # AST's whitespace-control interpretation of {{- ... -}}.
        try:
            tree = build_environment(salt="validation").parse("{{ " + native_match.group(1) + " }}")
        except TemplateSyntaxError:
            raise ValueError("steps_reference: invalid native expression syntax") from None
    if native and len(tree.body) == 1 and isinstance(tree.body[0], nodes.Output):
        emitted = [
            node
            for node in tree.body[0].nodes
            if not isinstance(node, nodes.TemplateData) or node.data.strip()
        ]
        if len(emitted) == 1:
            direct = _step_path(emitted[0], namespace)
    return StepReferences(frozenset(paths), native, direct)


def _native_expression(text: str) -> re.Match[str] | None:
    return re.fullmatch(r"\s*\{\{\s*((?:(?!\{\{|\}\}).)+?)\s*\}\}\s*", text, re.DOTALL)


def _step_path(node: nodes.Node, namespace: str = "steps") -> tuple[str, ...] | None:
    if isinstance(node, nodes.Name):
        return () if node.name == namespace and node.ctx == "load" else None
    if isinstance(node, (nodes.Getattr, nodes.Getitem)):
        parent = _step_path(node.node, namespace)
        if parent is not None:
            field = _static_field_name(node)
            if field is None or field.startswith("__"):
                raise ValueError("steps_reference: literal non-dunder keys required")
            return (*parent, field)
    return None


def _validate_namespace_operation(node: nodes.Node, namespace: str) -> None:
    uses_steps = _uses_namespace(node, namespace) or (
        isinstance(node, nodes.Name) and node.name == namespace
    )
    if uses_steps and isinstance(
        node, (nodes.Call, nodes.Assign, nodes.AssignBlock, nodes.For, nodes.With)
    ):
        raise ValueError("steps_reference: calls and namespace aliasing are unsupported")
    if (
        namespace == "answer"
        and uses_steps
        and isinstance(node, (nodes.Stmt, nodes.Slice))
        and not isinstance(node, nodes.Output)
    ):
        raise ValueError("answer is unavailable in template statements")


def _collect_step_paths(
    node: nodes.Node, paths: set[tuple[str, ...]], namespace: str = "steps"
) -> None:
    _validate_namespace_operation(node, namespace)
    path = _step_path(node, namespace)
    if path is not None:
        if namespace == "answer" and len(path) != 1:
            raise ValueError("answer requires a literal flat field")
        if namespace == "steps" and (len(path) < _STEP_FIELD_PATH_LENGTH or path[1] != "output"):
            raise ValueError("steps_reference: a declared output field is required")
        paths.add(path)
        return
    if isinstance(node, nodes.Name) and node.name == namespace:
        raise ValueError("steps_reference: namespace aliasing is unsupported")
    for child in node.iter_child_nodes():
        _collect_step_paths(child, paths, namespace)


def _field_references(tree: nodes.Template, namespace: str) -> set[str] | None:
    names = [node for node in tree.find_all(nodes.Name) if node.name == namespace]
    fields: set[str] = set()
    reads = 0
    for node in tree.find_all((nodes.Getattr, nodes.Getitem)):
        if not isinstance(node, (nodes.Getattr, nodes.Getitem)):
            continue
        if isinstance(node.node, (nodes.Getattr, nodes.Getitem)) and _uses_namespace(
            node.node, namespace
        ):
            return None
        if not isinstance(node.node, nodes.Name) or node.node.name != namespace:
            continue
        reads += 1
        field = _static_field_name(node)
        if field is None:
            return None
        fields.add(field)
    return fields if reads == len(names) else None


class ExpressionEngine:
    """Движок выражений одного прогона: окружение и рекурсивная подстановка.

    Держит одно окружение на прогон: ``unique_suffix`` привязан к ``salt``, а
    повторная компиляция шаблонов на каждый узел не нужна.
    """

    def __init__(self, *, salt: str) -> None:
        self._environment = build_environment(salt=salt)

    @property
    def environment(self) -> SandboxedEnvironment:
        """Окружение Jinja2 — вход для ``compile_expression`` и тестов фильтров."""
        return self._environment

    def render(self, value: object, context: Mapping[str, object]) -> object:
        """Рекурсивно отрендерить строки значения в контексте.

        Единственное выражение сохраняет тип; составной текст остаётся строкой.
        Объекты и массивы обходятся целиком, скаляры возвращаются как есть:
        вход действия может быть вложенной структурой, и шаблоны в ней должны
        вычисляться на любой глубине.
        """
        if isinstance(value, str):
            direct = _native_expression(value)
            if direct is not None:
                return self.evaluate(direct.group(1), context)
            return self._environment.from_string(value).render(context)
        if isinstance(value, dict):
            return {key: self.render(item, context) for key, item in value.items()}
        if isinstance(value, list):
            return [self.render(item, context) for item in value]
        return value

    def evaluate(self, expr: str, context: Mapping[str, object]) -> object:
        """Вычислить выражение и вернуть значение без приведения типа."""
        compiled = compile_expression(self._environment, expr)
        result = compiled(dict(context))
        if isinstance(result, Undefined):
            # StrictUndefined raises its original UndefinedError or SecurityError here.
            return str(result)
        return result

    def condition(self, expr: str, context: Mapping[str, object]) -> bool:
        """Вычислить предикат ребра; истина — только настоящий ``bool``.

        Jinja-выражение может дать строку, число или ``Undefined``; неявная
        истинность Python скрыла бы ошибку автора и выбрала ветку не по замыслу,
        поэтому не-``bool`` (включая неопределённое значение) — отказ, а не
        молчаливое ветвление.
        """
        result = self.evaluate(expr, context)
        if isinstance(result, bool):
            return result
        message = f"предикат ветки должен быть bool, получено {type(result).__name__}"
        raise ValueError(message)
