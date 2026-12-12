"""Каноническая идентичность шага: токен ``urm-step:sha256:``.

Токен — единый formatter ключа идемпотентности ``ActionContext`` и имени
сохранённого секретного вывода. Проверяются свойства, на которые опираются
журнал и повтор ретрая: стабильность, разделение фаз и отсутствие
кодирования/разбора ``:undo`` в непрозрачном ``node_id``.
"""

from __future__ import annotations

import hashlib
import json

from urm_worker.template_contract import (
    STEP_IDEMPOTENCY_PREFIX,
    step_idempotency_token,
)


def test_token_is_stable_and_prefixed() -> None:
    token = step_idempotency_token(temporal_run_id="run", node_id="node", phase="execution")

    assert token.startswith(STEP_IDEMPOTENCY_PREFIX)
    assert token == step_idempotency_token(temporal_run_id="run", node_id="node", phase="execution")


def test_opaque_node_with_undo_suffix_is_not_encoded_or_collided() -> None:
    """``x:undo`` — непрозрачный ``node_id``, а не суффиксная кодировка фазы.

    Токен literal-узла ``x:undo`` фазы execution не обязан совпадать с токеном
    узла ``x`` фазы compensation, а прежняя строка ``run:x:undo`` не является
    ни одним из них.
    """
    literal_undo = step_idempotency_token(
        temporal_run_id="run", node_id="x:undo", phase="execution"
    )
    compensation = step_idempotency_token(temporal_run_id="run", node_id="x", phase="compensation")

    assert literal_undo != compensation
    assert "run:x:undo" not in {literal_undo, compensation}


def test_phases_of_one_node_are_distinct() -> None:
    execution = step_idempotency_token(temporal_run_id="run", node_id="x", phase="execution")
    compensation = step_idempotency_token(temporal_run_id="run", node_id="x", phase="compensation")

    assert execution != compensation


def test_occurrences_are_distinct_and_retries_stable() -> None:
    first = step_idempotency_token(
        temporal_run_id="run", node_id="x", phase="execution", occurrence=1
    )
    retry = step_idempotency_token(
        temporal_run_id="run", node_id="x", phase="execution", occurrence=1
    )
    second = step_idempotency_token(
        temporal_run_id="run", node_id="x", phase="execution", occurrence=2
    )
    assert first == retry
    assert first != second
    first_encoding = json.dumps(
        {"temporal_run_id": "run", "node_id": "x", "phase": "execution"},
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=False,
    ).encode("utf-8")
    assert first == STEP_IDEMPOTENCY_PREFIX + hashlib.sha256(first_encoding).hexdigest()
