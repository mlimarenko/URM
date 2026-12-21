"""Разбор и проверки графа воркфлоу из ``docs/ru/workflows.md``.

Проверяется решение валидатора — какие графы он принимает, — а не pydantic:
формат ``schema_version: 1`` должен отвергать структуру, которую интерпретатор
не сможет исполнить, ещё на разборе.
"""

from __future__ import annotations

from typing import Any

import pytest
from pydantic import ValidationError

from urm_worker.graph import Graph

#: Пример §3.4 показывает все виды узлов, но его ``edges`` не соединяют
#: ``wait_start`` и ``approve`` и не ведут из ``sub``. Проверки достижимости и
#: завершения требуют пути из каждого узла, поэтому тест достраивает
#: недостающие рёбра, не меняя сами узлы.
DESIGN_EDGES: list[dict[str, Any]] = [
    {"from": "create", "to": "is_manager"},
    {"from": "is_manager", "to": "sub", "when": "true"},
    {"from": "is_manager", "to": None},
    {"from": "is_manager", "to": "wait_start", "when": "false"},
    {"from": "wait_start", "to": "approve"},
    {"from": "approve", "to": None},
    {"from": "sub", "to": None},
]


def _design() -> dict[str, Any]:
    return {
        "schema_version": 1,
        "start": "create",
        "nodes": [
            {
                "id": "create",
                "type": "action",
                "action": "directory.create_user",
                "inputs": {
                    "source": "{{ vars.directory.source }}",
                    "name": "{{ vars.account.name }}",
                    "ou": "{{ vars.directory.user_ou }}",
                    "password": "{{ steps.password.output.value }}",
                },
                "on_fail": "rollback",
                "retry": {"attempts": 3, "backoff": "10s"},
            },
            {"id": "is_manager", "type": "condition"},
            {"id": "wait_start", "type": "wait", "until": "{{ form.start_date }}"},
            {
                "id": "approve",
                "type": "approval",
                "assignees": "{{ vars.approvers }}",
                "timeout": "P7D",
            },
            {"id": "sub", "type": "subflow", "template": "org/mailbox", "inputs": {}},
        ],
        "edges": DESIGN_EDGES,
    }


def _minimal() -> dict[str, Any]:
    return {
        "schema_version": 1,
        "start": "start",
        "nodes": [
            {"id": "start", "type": "set", "values": {"x": 1}},
        ],
        "edges": [],
    }


def _refused(payload: dict[str, Any], fragment: str) -> None:
    with pytest.raises(ValidationError) as excinfo:
        Graph.model_validate(payload)
    assert fragment in str(excinfo.value)


def test_design_example_parses() -> None:
    graph = Graph.model_validate(_design())

    assert graph.schema_version == 1
    assert graph.start == "create"
    assert len(graph.nodes) == len(_design()["nodes"])
    assert graph.node("create").type == "action"
    assert [edge.to for edge in graph.outgoing("is_manager")] == ["sub", None, "wait_start"]


def test_edge_alias_from_is_readable_by_field_name() -> None:
    payload = _minimal()
    payload["edges"] = [{"from": "start", "to": None}]
    edge = Graph.model_validate(payload).edges[0]

    assert edge.from_ == "start"


def test_node_lookup_refuses_an_unknown_id() -> None:
    graph = Graph.model_validate(_design())

    with pytest.raises(KeyError):
        graph.node("ghost")


def test_duplicate_node_id_is_refused() -> None:
    payload = _minimal()
    payload["nodes"].append({"id": "start", "type": "set", "values": {}})

    _refused(payload, "дублирующийся узел 'start'")


def test_unknown_edge_endpoint_is_refused() -> None:
    payload = _minimal()
    payload["edges"].append({"from": "start", "to": "ghost"})

    _refused(payload, "ребро ссылается на несуществующий узел 'ghost'")


def test_missing_start_is_refused() -> None:
    payload = _minimal()
    payload["start"] = "ghost"

    _refused(payload, "start 'ghost' не существует")


def test_unreachable_node_is_refused() -> None:
    payload = _minimal()
    payload["nodes"].append({"id": "island", "type": "set", "values": {}})

    _refused(payload, "узел 'island' недостижим из start")


def test_node_without_outgoing_edges_terminates() -> None:
    graph = Graph.model_validate(_minimal())

    assert graph.outgoing("start") == []


def test_edge_to_null_terminates_the_branch() -> None:
    payload = _minimal()
    payload["edges"] = [{"from": "start", "to": None}]

    graph = Graph.model_validate(payload)

    assert graph.edges[0].to is None


def test_explicit_null_edge_when_is_refused() -> None:
    """Absent ``when`` is a default branch; an explicit ``null`` is not."""
    payload = _minimal()
    payload["nodes"].append({"id": "after", "type": "set", "values": {}})
    payload["edges"] = [
        {"from": "start", "to": "after"},
        {"from": "start", "to": None, "when": None},
    ]

    _refused(payload, "when")


def test_two_default_edges_are_refused() -> None:
    payload = _minimal()
    payload["nodes"].append({"id": "after", "type": "set", "values": {}})
    payload["edges"] = [{"from": "start", "to": "after"}, {"from": "start", "to": None}]

    _refused(payload, "более одного ребра по умолчанию")


def test_guarded_edges_without_a_default_are_refused() -> None:
    payload = _minimal()
    payload["nodes"].append({"id": "after", "type": "set", "values": {}})
    payload["edges"] = [{"from": "start", "to": "after", "when": "true"}]

    _refused(payload, "безусловное ребро по умолчанию")


def test_closed_cycle_is_refused() -> None:
    payload = _minimal()
    payload["start"] = "a"
    payload["nodes"] = [
        {"id": "a", "type": "set", "values": {}},
        {"id": "b", "type": "set", "values": {}},
    ]
    payload["edges"] = [{"from": "a", "to": "b"}, {"from": "b", "to": "a"}]

    _refused(payload, "не имеет пути к завершению")


@pytest.mark.parametrize(
    ("right_join", "returns_to_fork", "message"),
    [
        pytest.param("first", False, None, id="local-cycle-and-join-boundary"),
        pytest.param(
            "first",
            True,
            "ветка parallel-узла 'split' не должна возвращаться в развилку",
            id="return-to-fork",
        ),
        pytest.param(
            "second",
            False,
            "ветки parallel-узла 'split' не могут сходиться в нескольких join",
            id="different-joins",
        ),
        pytest.param(
            "second",
            True,
            "ветка parallel-узла 'split' не должна возвращаться в развилку",
            id="return-to-fork-before-different-joins",
        ),
    ],
)
def test_parallel_region_validation(
    right_join: str, returns_to_fork: bool, message: str | None
) -> None:
    payload: dict[str, Any] = {
        "schema_version": 1,
        "start": "split",
        "nodes": [
            {"id": "split", "type": "parallel"},
            {"id": "left", "type": "condition"},
            {"id": "right", "type": "condition"},
            {"id": "first", "type": "join"},
            {"id": "second", "type": "join"},
        ],
        "edges": [
            {"from": "split", "to": "left"},
            {"from": "split", "to": "right"},
            {"from": "left", "to": "left", "when": "false"},
            {"from": "left", "to": "first"},
            {"from": "right", "to": right_join},
            # A join beyond the first join is outside this parallel region.
            {"from": "first", "to": "second"},
        ],
    }
    if returns_to_fork:
        payload["edges"].append({"from": "right", "to": "split", "when": "false"})
    if message is None:
        Graph.model_validate(payload)
    else:
        _refused(payload, message)


@pytest.mark.parametrize("version", [True, 1.0, "1", 2])
def test_schema_version_must_be_the_integer_one(version: object) -> None:
    payload = _minimal()
    payload["schema_version"] = version

    with pytest.raises(ValidationError):
        Graph.model_validate(payload)


def test_an_extra_top_level_key_is_refused() -> None:
    payload = _minimal()
    payload["bogus"] = 1

    _refused(payload, "bogus")


def test_an_extra_node_key_is_refused() -> None:
    payload = _minimal()
    payload["nodes"][0]["bogus"] = 1

    _refused(payload, "bogus")


def test_an_unknown_node_type_is_refused() -> None:
    payload = _minimal()
    payload["nodes"][0]["type"] = "loop"

    _refused(payload, "loop")


@pytest.mark.parametrize("name", ["Создать почту {{ form.name }}", "📬" * 160])
def test_readable_name_roundtrips_without_changing_identity(name: str) -> None:
    payload = _minimal()
    for node in payload["nodes"]:
        node["name"] = name
    payload["edges"] = [{"from": "start", "to": None}]
    graph = Graph.model_validate(payload)
    restored = Graph.model_validate_json(graph.model_dump_json())
    assert restored.node("start").name == name
    assert restored.start == "start"
    assert restored.edges[0].from_ == "start"
    assert restored.edges[0].to is None


def test_absent_names_serialize_as_absence_not_null() -> None:
    graph = Graph.model_validate(_minimal())
    assert all("name" not in node for node in graph.model_dump()["nodes"])
    Graph.model_validate_json(graph.model_dump_json())


def _late_form() -> dict[str, Any]:
    payload = _minimal()
    payload["nodes"][0] = {
        "id": "start",
        "type": "form",
        "form": {"kind": "catalog", "name": "details"},
    }
    return payload


@pytest.mark.parametrize("field", ["version", "revision"])
def test_catalog_form_authoring_reference_rejects_publication_pins(field: str) -> None:
    payload = _late_form()
    payload["nodes"][0]["form"][field] = 1
    with pytest.raises(ValidationError, match="Extra inputs are not permitted"):
        Graph.model_validate(payload)


@pytest.mark.parametrize(
    "timeout", ["PT72H", "P1DT2H3M4.5S", "PT0.000001S", "10s", "5m", "1h", "1d"]
)
def test_late_form_positive_timeout_roundtrips(timeout: str) -> None:
    payload = _late_form()
    payload["nodes"][0]["timeout"] = timeout
    graph = Graph.model_validate(payload)
    restored = Graph.model_validate_json(graph.model_dump_json())
    assert restored.node("start").model_dump()["timeout"] == timeout


@pytest.mark.parametrize(
    "timeout",
    [
        None,
        1,
        False,
        "",
        "P",
        "PT",
        "P1DT",
        "PT0S",
        "0s",
        "PT-1S",
        "-1s",
        "PT1S1H",
        "P1M",
        "PT.5S",
        "PT1.S",
        "PT1.2.3S",
        "PT1e2S",
        "PT1H1H",
        "PT0.0000001S",
        "P1000000000D",
        "PT" + "9" * 400 + "S",
        "PT١S",
        "{{ form.timeout }}",
        "2030-01-02T09:00:00Z",
    ],
)
def test_late_form_refuses_nonpositive_dynamic_or_unrepresentable_timeout(timeout: object) -> None:
    payload = _late_form()
    payload["nodes"][0]["timeout"] = timeout
    _refused(payload, "timeout must be a positive literal duration")


def test_late_form_absent_timeout_roundtrips_as_absence() -> None:
    graph = Graph.model_validate(_late_form())
    assert "timeout" not in graph.model_dump()["nodes"][0]
    Graph.model_validate_json(graph.model_dump_json())


@pytest.mark.parametrize("key", ["assignees", "on_timeout", "on_fail", "inputs"])
def test_late_form_has_no_assignees_or_custom_failure_branch(key: str) -> None:
    payload = _late_form()
    payload["nodes"][0][key] = "ignored"
    _refused(payload, "Extra inputs are not permitted")


def test_late_inline_form_reuses_scalar_schema_validation() -> None:
    payload = _late_form()
    schema: dict[str, Any] = {
        "type": "object",
        "title": "Details",
        "properties": {"amount": {"type": "integer", "title": "Amount", "default": 0}},
        "required": ["amount"],
        "additionalProperties": False,
    }
    payload["nodes"][0]["form"] = {"kind": "inline", "schema": schema}
    Graph.model_validate(payload)
    schema["properties"]["amount"]["type"] = "object"
    with pytest.raises(ValidationError):
        Graph.model_validate(payload)


@pytest.mark.parametrize("name", [None, 7, "", " ", "Почта\nСоздать", "a\x7fb", "📬" * 161])
def test_invalid_display_names_are_refused(name: object) -> None:
    payload = _minimal()
    payload["nodes"][0]["name"] = name
    _refused(payload, "name")
