"""Фильтры продукта и песочница выражений.

Проверяется решение движка — какие значения он вычисляет и что запрещает, — а
не установка Jinja2: язык выражений один для действия, условия и предпросмотра
редактора (``docs/ru/workflows.md``, D-3).
"""

from __future__ import annotations

import hashlib
import json
from datetime import date, datetime
from pathlib import Path
from typing import Any

import pytest
from jinja2.exceptions import SecurityError, TemplateSyntaxError, UndefinedError
from jinja2.sandbox import SandboxedEnvironment, unsafe

from urm_worker.expressions import (
    PRODUCT_FILTERS,
    ExpressionEngine,
    build_environment,
    compile_expression,
    step_references,
)


def test_build_environment_registers_the_product_filters() -> None:
    env = build_environment(salt="run")

    assert set(PRODUCT_FILTERS) <= set(env.filters)
    assert isinstance(env, SandboxedEnvironment)


@pytest.mark.parametrize(
    "case", json.loads((Path(__file__).parent / "fixtures/step_bindings.json").read_text())["cases"]
)
def test_static_step_ast_shared_parity(case: dict[str, Any]) -> None:
    if "surrogate_codes" in case:
        # Python AST retains UTF-16 surrogate units; Rust JSON field names
        # cannot represent them. In particular a pair must not alias an emoji.
        references = step_references(case["text"])
        path = ("producer", "output", "".join(chr(code) for code in case["surrogate_codes"]))
        assert references.paths == {path}
        assert references.direct == path
        assert references.native
        return
    if case.get("reject"):
        target_text = case["text"]
        target_expression = case.get("expression", False)
        with pytest.raises(ValueError, match="steps_reference"):
            step_references(target_text, expression=target_expression)
        return
    references = step_references(case["text"], expression=case.get("expression", False))
    assert references.paths == {tuple(path) for path in case["paths"]}
    assert references.native == case["native"]
    assert references.direct == (tuple(case["direct"]) if case["direct"] else None)


@pytest.mark.parametrize(
    ("text", "paths", "direct"),
    [
        ("{{ steps.a.output.value }}", {("a", "output", "value")}, ("a", "output", "value")),
        (
            "{{ steps['a']['output']['value'] }}",
            {("a", "output", "value")},
            ("a", "output", "value"),
        ),
        (
            "{{ steps.a.output.person.name }}",
            {("a", "output", "person", "name")},
            ("a", "output", "person", "name"),
        ),
        ("hello {{ steps.a.output.value }}", {("a", "output", "value")}, None),
        ('{{ "steps.unknown.output.value" }}', set(), None),
        ("{# {{ steps.unknown.output.value }} #}", set(), None),
        ("literal steps.unknown.output.value", set(), None),
        ("{{ vars.steps }}", set(), None),
    ],
)
def test_step_paths_are_actual_ast_reads(
    text: str, paths: set[tuple[str, ...]], direct: tuple[str, ...] | None
) -> None:
    references = step_references(text)
    assert references.paths == paths
    assert references.direct == direct


@pytest.mark.parametrize(
    "text",
    [
        "{{ steps }}",
        "{{ steps.a }}",
        "{{ steps.a.output }}",
        "{{ steps[vars.key].output.value }}",
        "{{ steps.a.output[vars.key] }}",
        "{{ steps.a.output.value[0] }}",
        "{{ steps.a.output.value() }}",
        "{{ fn(steps.a.output.value) }}",
        "{{ steps.a.output.__class__ }}",
        "{% set alias = steps.a.output.value %}{{ alias }}",
        "{% for alias in steps.a.output.value %}{{ alias }}{% endfor %}",
    ],
)
def test_step_paths_refuse_unclassifiable_access(text: str) -> None:
    with pytest.raises(ValueError, match="steps_reference"):
        step_references(text)


def test_translit_maps_cyrillic_to_latin() -> None:
    engine = ExpressionEngine(salt="run")

    assert engine.environment.filters["translit"]("Ёж и Щука") == "Ezh i Shchuka"
    assert engine.environment.filters["translit"]("Подъезд") == "Podezd"


def test_translit_coerces_a_non_string() -> None:
    engine = ExpressionEngine(salt="run")

    assert engine.environment.filters["translit"](42) == "42"


def test_lower_lowercases_any_value() -> None:
    engine = ExpressionEngine(salt="run")

    assert engine.environment.filters["lower"]("ВАНЯ") == "ваня"
    assert engine.environment.filters["lower"](7) == "7"


def test_slug_keeps_only_latin_digits_and_single_dashes() -> None:
    engine = ExpressionEngine(salt="run")

    assert engine.environment.filters["slug"]("Привет, мир!") == "privet-mir"
    assert engine.environment.filters["slug"]("  ___  ") == ""


def test_unique_suffix_is_a_salted_sha256_prefix() -> None:
    engine = ExpressionEngine(salt="run-1")

    expected = hashlib.sha256(b"run-1:jdoe").hexdigest()[:6]
    assert engine.environment.filters["unique_suffix"]("jdoe") == expected


def test_unique_suffix_honours_length_and_the_bound_salt() -> None:
    engine = ExpressionEngine(salt="run-1")
    length = 10

    assert len(engine.environment.filters["unique_suffix"]("jdoe", length)) == length
    assert engine.environment.filters["unique_suffix"]("jdoe") != (
        ExpressionEngine(salt="run-2").environment.filters["unique_suffix"]("jdoe")
    )


def test_two_engines_with_one_salt_replay_the_same_suffix() -> None:
    """Повторный разбор того же прогона должен дать тот же суффикс: иначе
    ретрай шага создал бы вторую учётку."""
    first = ExpressionEngine(salt="run-1").environment.filters["unique_suffix"]
    second = ExpressionEngine(salt="run-1").environment.filters["unique_suffix"]

    assert first("jdoe") == second("jdoe")


def test_date_renders_datetime_date_and_iso_string() -> None:
    engine = ExpressionEngine(salt="run")

    assert engine.environment.filters["date"](datetime(2026, 1, 2, 3, 4, 5)) == "2026-01-02"
    assert engine.environment.filters["date"](date(2026, 5, 6)) == "2026-05-06"
    assert engine.environment.filters["date"]("2026-01-02T03:04:05", "%d.%m.%Y") == "02.01.2026"


def test_date_refuses_a_value_that_is_not_a_date() -> None:
    engine = ExpressionEngine(salt="run")

    with pytest.raises(ValueError, match="фильтр date"):
        engine.environment.filters["date"](7)


def test_compile_expression_evaluates_a_form_field() -> None:
    env = build_environment(salt="run")

    expr = compile_expression(env, "form.is_manager")

    assert expr({"form": {"is_manager": True}}) is True


def test_condition_returns_a_bool() -> None:
    engine = ExpressionEngine(salt="run")

    assert engine.condition("form.is_manager", {"form": {"is_manager": True}}) is True
    assert engine.condition("form.is_manager", {"form": {"is_manager": False}}) is False


@pytest.mark.parametrize(
    "expression", ["'yes'", "''", "'false'", "0", "1", "[]", "['x']", "{}", "none"]
)
def test_condition_rejects_non_boolean_results(expression: str) -> None:
    engine = ExpressionEngine(salt="strict-branch")

    with pytest.raises(ValueError, match="bool"):
        engine.condition(expression, {})


def test_condition_rejects_undefined_instead_of_selecting_default() -> None:
    engine = ExpressionEngine(salt="strict-branch")

    with pytest.raises(UndefinedError):
        engine.condition("form.missing", {"form": {}})


@pytest.mark.parametrize("expression", ["{{ true }}", "true and"])
def test_condition_propagates_expression_syntax_errors(expression: str) -> None:
    engine = ExpressionEngine(salt="strict-branch")

    with pytest.raises(TemplateSyntaxError):
        engine.condition(expression, {})


def test_condition_propagates_evaluation_errors() -> None:
    engine = ExpressionEngine(salt="strict-branch")

    with pytest.raises(ZeroDivisionError):
        engine.condition("1 / 0", {})


def test_direct_form_list_binding_preserves_list_order() -> None:
    engine = ExpressionEngine(salt="typed-list")
    groups = ["configured-second", "configured-first"]

    assert engine.render("{{ form.groups }}", {"form": {"groups": groups}}) == groups


@pytest.mark.parametrize("namespace", ["form", "vars", "steps"])
def test_mapping_fields_win_over_dictionary_methods(namespace: str) -> None:
    engine = ExpressionEngine(salt="mapping-fields")
    values = {"items": ["second", "first"], "values": "chosen", "keys": False, "foo": 0}
    context = {namespace: values}

    assert engine.render(f"{{{{ {namespace}.items }}}}", context) == values["items"]
    assert engine.evaluate(f"{namespace}.values", context) == "chosen"
    assert engine.condition(f"{namespace}.keys", context) is False
    assert engine.evaluate(f"{namespace}.foo", context) == 0
    assert engine.condition(f"{namespace}.values == 'chosen'", context) is True


@pytest.mark.parametrize("expression", ["form.get", "form['get']", "vars.items", "steps.values"])
def test_mapping_missing_method_names_are_undefined(expression: str) -> None:
    engine = ExpressionEngine(salt="mapping-fields")

    with pytest.raises(UndefinedError):
        engine.evaluate(expression, {"form": {}, "vars": {}, "steps": {}})


@pytest.mark.parametrize("expression", ["form.__class__", "form['__class__']"])
def test_mapping_dunder_fields_stay_blocked_even_when_declared(expression: str) -> None:
    engine = ExpressionEngine(salt="mapping-fields")

    with pytest.raises(SecurityError):
        engine.evaluate(expression, {"form": {"__class__": "untrusted"}})


def test_mapping_field_lookup_in_text_and_attr_filter() -> None:
    engine = ExpressionEngine(salt="mapping-fields")
    context = {"form": {"items": ["b", "a"], "values": "chosen"}}

    assert engine.render("Selected: {{ form.values }}", context) == "Selected: chosen"
    assert engine.evaluate("form | attr('items')", context) == ["b", "a"]


def test_field_sandbox_keeps_unsafe_callable_restriction() -> None:
    engine = ExpressionEngine(salt="mapping-fields")

    @unsafe
    def forbidden() -> str:
        raise AssertionError("unsafe callable must not execute")

    with pytest.raises(SecurityError):
        engine.evaluate("form.callback()", {"form": {"callback": forbidden}})


@pytest.mark.parametrize("expression", ["value._private", "value['_private']"])
def test_field_sandbox_keeps_non_mapping_private_attributes_blocked(expression: str) -> None:
    engine = ExpressionEngine(salt="mapping-fields")

    class AttributeValue:
        _private = "untrusted"

    context = {"value": AttributeValue()}
    with pytest.raises(SecurityError):
        engine.evaluate(expression, context)


def test_render_walks_a_nested_value() -> None:
    engine = ExpressionEngine(salt="run")

    rendered = engine.render(
        {"name": "{{ form.name }}", "tags": ["{{ form.name }}", 5]},
        {"form": {"name": "vanya"}},
    )

    assert rendered == {"name": "vanya", "tags": ["vanya", 5]}


def test_render_leaves_a_scalar_alone() -> None:
    engine = ExpressionEngine(salt="run")
    value = 5

    assert engine.render(value, {}) == value


def test_render_refuses_a_missing_variable() -> None:
    engine = ExpressionEngine(salt="run")

    with pytest.raises(UndefinedError):
        engine.render("{{ form.missing }}", {"form": {}})


def test_sandbox_refuses_an_attribute_escape() -> None:
    engine = ExpressionEngine(salt="run")

    with pytest.raises(SecurityError):
        engine.render("{{ ''.__class__ }}", {})


def test_output_fields_read_declared_values_never_dict_methods() -> None:
    """Step outputs must resolve declared field values, not dict methods.

    A field named ``items`` would otherwise compare as the bound ``dict.items``
    method, and a legal underscore-prefixed field like ``_answer`` must stay
    readable through the sandbox's item fallback.
    """
    engine = ExpressionEngine(salt="run")
    context = {
        "steps": {
            "ask": {
                "output": {
                    "_answer": "yes",
                    "items": "yes",
                    "get": "plain",
                    "password": "secret://x",
                }
            }
        }
    }

    assert engine.condition("steps.ask.output.items == 'yes'", context) is True
    assert engine.evaluate("steps.ask.output._answer", context) == "yes"
    assert engine.evaluate("steps.ask.output.get", context) == "plain"


def test_output_fields_keep_private_attributes_blocked() -> None:
    engine = ExpressionEngine(salt="run")
    context = {"steps": {"ask": {"output": {"_answer": "yes"}}}}

    with pytest.raises(SecurityError):
        engine.evaluate("steps.ask.output.__class__", context)


def test_output_fields_call_cannot_alias_a_sealed_reference() -> None:
    """``output.get('password')`` must not reach the sealed reference."""
    engine = ExpressionEngine(salt="run")
    context = {"steps": {"ask": {"output": {"get": "plain", "password": "secret://x"}}}}

    with pytest.raises(TypeError):
        engine.evaluate("steps.ask.output.get('password')", context)
