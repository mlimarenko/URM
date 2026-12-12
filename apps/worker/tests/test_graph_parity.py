"""Кросс-языковая сверка воркера с Rust-валидатором по общей фикстуре.

Rust-валидатор владеет вердиктом сохранения: код, JSON-Pointer и точное
сообщение. Воркер владеет разбором: ``Graph.model_validate`` должен отвергнуть
каждый структурный дефект, который отвергает Rust. Фикстура
``tests/fixtures/graph_diagnostics.json`` держит оба вердикта рядом, поэтому
расхождение видно здесь как падение теста, а не как прогон, упавший на
середине.

Сверка только структурная. Имена действий и секреты воркер разрешает через
внутренний API на dry-run, а не из манифеста плагина, поэтому такие случаи
помечены ``worker_verdict: "accept"`` и несут ``worker_reason``.
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any, cast

import pytest
from pydantic import ValidationError

from urm_worker.graph import Graph

_REPO_ROOT = Path(__file__).resolve().parents[3]
_TEMPLATES_DIR = _REPO_ROOT / "templates"
_FIXTURE = Path(__file__).resolve().parent / "fixtures" / "graph_diagnostics.json"


def _load_cases() -> list[dict[str, Any]]:
    fixture = json.loads(_FIXTURE.read_text(encoding="utf-8"))
    return cast("list[dict[str, Any]]", fixture["cases"])


_CASES = _load_cases()
_CASE_IDS = [str(case["name"]) for case in _CASES]


def test_catalog_documents_pass_the_worker_model() -> None:
    """Каждый документ каталога структурно приемлем для воркера.

    Это структурный вердикт, а не исполнимость: API дополнительно сверяет имена
    действий с манифестами плагинов, которых у воркера нет.
    """
    documents = sorted(_TEMPLATES_DIR.glob("*.json"))

    assert documents, f"no catalog documents under {_TEMPLATES_DIR}"

    for path in documents:
        Graph.model_validate(json.loads(path.read_text(encoding="utf-8")))


@pytest.mark.parametrize("case", _CASES, ids=_CASE_IDS)
def test_worker_verdict_matches_the_fixture(case: dict[str, Any]) -> None:
    """Вердикт воркера совпадает с замороженным ``worker_verdict``."""
    body = case["body"]
    verdict = case["worker_verdict"]

    if verdict == "reject":
        with pytest.raises(ValidationError):
            Graph.model_validate(body)
    elif verdict == "accept":
        Graph.model_validate(body)
        reason = case["worker_reason"]
        assert isinstance(reason, str), case["name"]
        assert reason.strip(), case["name"]
    else:
        pytest.fail(f"unknown worker_verdict {verdict!r} for {case['name']!r}")
