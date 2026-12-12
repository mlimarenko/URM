"""Secret transport stays references-only until an action is invoked."""

from __future__ import annotations

import asyncio
import base64
import json
import sys
import uuid
from pathlib import Path
from typing import Any

import pytest
from _catalog import catalog_source_id
from execution_fixtures import manifest_from_test_specs
from google.protobuf.message import Message
from pydantic import BaseModel, Field
from temporalio import activity
from temporalio.api.common.v1 import Payload, Payloads
from temporalio.client import WorkflowHistory
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Worker

from urm_worker import template_activities
from urm_worker.config import WorkerConfig
from urm_worker.expressions import EXPRESSION_ENGINE_VERSION, PRODUCT_FILTERS
from urm_worker.graph import Graph
from urm_worker.internal_api import StepSecretWrite
from urm_worker.plugins import (
    ActionContext,
    ActionSpec,
    Secret,
    SecretRef,
    SecretResolver,
    ToolArtifact,
)
from urm_worker.run_contract import (
    REPORT_RUN_ACTIVITY,
    CapturedToolArtifact,
    RunReport,
    ToolResultBatch,
)
from urm_worker.run_template import RunTemplate
from urm_worker.template_activities import TemplateActivities
from urm_worker.template_contract import (
    COMPENSATE_ACTION_ACTIVITY,
    FINISH_TEMPLATE_RUN_ACTIVITY,
    ExpressionEngineVersion,
    FinishTemplateRun,
    JournalAttemptClose,
    JournalStepOpen,
    JournalStepOpened,
    RunTemplateInput,
    RunTemplateResult,
    RunTemplateSnapshot,
    step_idempotency_token,
)
from urm_worker.temporal import DATA_CONVERTER

_TOKEN = "test-token"
_CANARY = "canary-generated-not-a-real-secret"
_FORM_CANARY = "canary-form-not-a-real-secret"
_SECRET_SCHEME = "secret://"
_ACTION_SPECS: dict[str, ActionSpec] = {}
_JOURNAL_REPORTS: list[JournalAttemptClose] = []


@pytest.fixture(autouse=True)
def _stub_journal_transport(monkeypatch: pytest.MonkeyPatch) -> None:
    """Журнальный HTTP-путь подменён: тест про секреты, а не про транспорт API."""

    async def _open(_run: str, payload: JournalStepOpen, **_kwargs: object) -> JournalStepOpened:
        return JournalStepOpened(
            step_id=f"step-{payload.node_id}",
            attempt_id="attempt",
            next_seq=1,
            next_invocation=1,
            artifact_bytes=0,
        )

    monkeypatch.setattr(sys.modules[__name__], "_JOURNAL_REPORTS", [])

    async def _close(
        _step: str, _attempt: int, body: JournalAttemptClose, **_kwargs: object
    ) -> None:
        _JOURNAL_REPORTS.append(body)

    monkeypatch.setattr(template_activities, "open_journal_step", _open)
    monkeypatch.setattr(template_activities, "close_journal_attempt", _close)


class _PasswordInput(BaseModel):
    password: str = Field(json_schema_extra={"writeOnly": True})


class _NoInput(BaseModel):
    pass


class _PasswordOutput(BaseModel):
    password: str = Field(json_schema_extra={"writeOnly": True})


class _DeliveredInput(BaseModel):
    body: str


class _DeliveredOutput(BaseModel):
    delivered: bool


class _SetPasswordInput(BaseModel):
    source: dict[str, Any]
    address: str
    password: str = Field(json_schema_extra={"writeOnly": True})


class _SetPasswordOutput(BaseModel):
    address: str
    credentials: int


class _SourceConfig(BaseModel):
    """Конфигурация источника так, как её носит ``GET /internal/sources``.

    Секрет здесь — только ссылка (``password_ref``), значения нет; обработчик
    разрешает её через ``ctx.secret`` в момент использования.
    """

    host: str
    password_ref: SecretRef


class _SourceConsumeIn(BaseModel):
    source: _SourceConfig
    address: str


class _SourceConsumeOut(BaseModel):
    accepted: bool


def _snapshot(graph: Graph) -> RunTemplateSnapshot:
    return RunTemplateSnapshot(
        template_run_request_id="run-1",
        graph=graph,
        execution_manifest=manifest_from_test_specs(graph, _ACTION_SPECS.__getitem__),
        expression_engine=ExpressionEngineVersion(
            version=EXPRESSION_ENGINE_VERSION, filters=list(PRODUCT_FILTERS)
        ),
    )


def _request(graph: Graph, variables: dict[str, str]) -> RunTemplateInput:
    return RunTemplateInput(
        id="run-1",
        template_name="secret-transport",
        template_revision=1,
        snapshot=_snapshot(graph),
        variables=variables,
    )


def _history_text(history: WorkflowHistory) -> str:
    payloads: list[Payload] = []

    def visit(value: Message) -> None:
        for _field, child in value.ListFields():
            if isinstance(child, Payload):
                payloads.append(child)
            elif isinstance(child, Payloads):
                payloads.extend(child.payloads)
            elif isinstance(child, Message):
                visit(child)

    for event in history.events:
        visit(event)
    return json.dumps(DATA_CONVERTER.payload_converter.from_payloads(payloads), default=str)


async def _run(
    temporal_env: WorkflowEnvironment, request: RunTemplateInput
) -> tuple[RunTemplateResult, WorkflowHistory, list[JournalAttemptClose]]:
    queue = f"urm-secret-transport-{uuid.uuid4()}"
    activities = TemplateActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(_report: RunReport) -> None:
        return None

    @activity.defn(name=FINISH_TEMPLATE_RUN_ACTIVITY)
    async def finish_run(_finish: FinishTemplateRun) -> None:
        return None

    async with Worker(
        temporal_env.client,
        task_queue=queue,
        workflows=[RunTemplate],
        activities=[
            activities.execute_action,
            activities.compensate_action,
            report_run,
            finish_run,
        ],
    ):
        handle = await temporal_env.client.start_workflow(
            RunTemplate.run, request, id=f"template-run-{uuid.uuid4()}", task_queue=queue
        )
        result = RunTemplateResult.model_validate(
            await asyncio.wait_for(handle.result(), timeout=20)
        )
        history = await handle.fetch_history()
    _ = COMPENSATE_ACTION_ACTIVITY
    return result, history, list(_JOURNAL_REPORTS)


def _patch_actions(
    monkeypatch: pytest.MonkeyPatch,
    specs: dict[str, ActionSpec],
    store: dict[str, str],
    *,
    sources: dict[str, dict[str, Any]] | None = None,
) -> None:
    monkeypatch.setattr(sys.modules[__name__], "_ACTION_SPECS", specs)

    def find(name: str, **_kwargs: object) -> ActionSpec:
        return specs[name]

    async def store_step_secret(step_id: str, write: StepSecretWrite, **_kwargs: object) -> None:
        assert step_id.startswith("step-")
        assert write.attempt >= 1
        store[write.name] = write.value.get_secret_value()

    def resolver(**_kwargs: object) -> SecretResolver:
        async def resolve(ref: object) -> Secret:
            return Secret(store[str(ref).removeprefix(_SECRET_SCHEME)])

        return resolve

    async def resolve_source(name: str, **_kwargs: object) -> dict[str, Any]:
        return sources[name] if sources is not None else {}

    monkeypatch.setattr(template_activities, "find_action", find)
    monkeypatch.setattr(template_activities, "store_step_secret", store_step_secret)
    monkeypatch.setattr(template_activities, "secret_resolver", resolver)
    monkeypatch.setattr(template_activities, "_resolve_source", resolve_source)
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)

    async def ignore_logs(*_args: object, **_kwargs: object) -> None:
        """Доставка строк лога здесь не проверяется: тест про транспорт секретов."""

    monkeypatch.setattr(template_activities, "report_step_logs", ignore_logs)


@pytest.mark.asyncio(loop_scope="session")
async def test_binary_artifact_is_delivered_outside_the_actual_temporal_history(
    temporal_env: WorkflowEnvironment,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    content = b"urm-artifact-history-fixture\x00\xff" + bytes(range(256))
    encoded = base64.b64encode(content).decode("ascii")
    report = tmp_path / "attachment.bin"
    report.write_bytes(content)
    deliveries: list[ToolResultBatch] = []

    async def capture(ctx: ActionContext, _inputs: BaseModel) -> _DeliveredOutput:
        await ctx.run_tool(
            [sys.executable, "-c", "pass"],
            tool="fixture.binary-history",
            timeout_seconds=5,
            artifacts=[ToolArtifact(name="history-proof-attachment", path=report)],
        )
        return _DeliveredOutput(delivered=True)

    async def post(step: str, batch: ToolResultBatch, **_kwargs: object) -> None:
        assert step == "step-capture"
        deliveries.append(batch.model_copy(deep=True))

    _patch_actions(
        monkeypatch,
        {
            "test.capture-artifact": ActionSpec(
                "test.capture-artifact", _NoInput, _DeliveredOutput, capture
            )
        },
        {},
    )
    monkeypatch.setattr(template_activities, "report_step_tools", post)
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "capture",
            "nodes": [
                {
                    "id": "capture",
                    "type": "action",
                    "action": "test.capture-artifact",
                    "inputs": {},
                },
            ],
            "edges": [{"from": "capture", "to": None}],
        }
    )
    result, history, reports = await _run(temporal_env, _request(graph, {}))
    assert result.status == "succeeded"
    assert len(deliveries) == 1
    artifact = deliveries[0].results[0].artifacts[0]
    assert isinstance(artifact, CapturedToolArtifact)
    assert base64.b64decode(artifact.content_base64) == content
    history_text = _history_text(history)
    # Positive controls: this is the completed workflow's nonempty history.
    assert "test.capture-artifact" in history_text
    assert '"delivered": true' in history_text
    assert encoded not in history_text
    assert "history-proof-attachment" not in history_text
    raw_history = b"".join(event.SerializeToString() for event in history.events)
    assert content not in raw_history
    assert encoded.encode("ascii") not in raw_history
    assert "history-proof-attachment" not in raw_history.decode("utf-8", errors="replace")
    report_text = json.dumps([item.model_dump(mode="json") for item in reports])
    assert encoded not in report_text
    assert "history-proof-attachment" not in report_text


@pytest.mark.asyncio(loop_scope="session")
async def test_form_secret_reference_reaches_handler_but_not_history(
    temporal_env: WorkflowEnvironment, monkeypatch: pytest.MonkeyPatch
) -> None:
    received: list[str] = []

    async def consume(_ctx: ActionContext, parsed: BaseModel) -> _DeliveredOutput:
        received.append(_PasswordInput.model_validate(parsed).password)
        return _DeliveredOutput(delivered=True)

    store = {"form-password": _FORM_CANARY}
    _patch_actions(
        monkeypatch,
        {"test.consume": ActionSpec("test.consume", _PasswordInput, _DeliveredOutput, consume)},
        store,
    )
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "consume",
            "nodes": [
                {
                    "id": "consume",
                    "type": "action",
                    "action": "test.consume",
                    "inputs": {"password": "{{ form.password }}"},
                },
            ],
            "edges": [{"from": "consume", "to": None}],
        }
    )

    result, history, reports = await _run(
        temporal_env, _request(graph, {"password": "secret://form-password"})
    )

    assert result.status == "succeeded"
    assert received == [_FORM_CANARY]
    history_text = _history_text(history)
    report_text = json.dumps([report.model_dump(mode="json") for report in reports])
    assert _FORM_CANARY not in history_text
    assert _FORM_CANARY not in report_text
    assert "secret://form-password" in history_text
    assert "[redacted]" in report_text


@pytest.mark.asyncio(loop_scope="session")
async def test_produced_secret_reference_reaches_next_action_but_not_history(
    temporal_env: WorkflowEnvironment, monkeypatch: pytest.MonkeyPatch
) -> None:
    received: list[str] = []

    async def produce(_ctx: ActionContext, _inp: BaseModel) -> _PasswordOutput:
        return _PasswordOutput(password=_CANARY)

    async def consume(_ctx: ActionContext, parsed: BaseModel) -> _DeliveredOutput:
        received.append(_PasswordInput.model_validate(parsed).password)
        return _DeliveredOutput(delivered=True)

    store: dict[str, str] = {}
    _patch_actions(
        monkeypatch,
        {
            "test.produce": ActionSpec("test.produce", _NoInput, _PasswordOutput, produce),
            "test.consume": ActionSpec("test.consume", _PasswordInput, _DeliveredOutput, consume),
        },
        store,
    )
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "produce",
            "nodes": [
                {"id": "produce", "type": "action", "action": "test.produce", "inputs": {}},
                {
                    "id": "consume",
                    "type": "action",
                    "action": "test.consume",
                    "inputs": {"password": "{{ steps.produce.output.password }}"},
                },
            ],
            "edges": [{"from": "produce", "to": "consume"}, {"from": "consume", "to": None}],
        }
    )

    result, history, reports = await _run(temporal_env, _request(graph, {}))

    reference = _SECRET_SCHEME + template_activities._secret_store_name(
        step_idempotency_token(
            temporal_run_id=history.events[
                0
            ].workflow_execution_started_event_attributes.original_execution_run_id,
            node_id="produce",
            phase="execution",
        ),
        "password",
    )
    assert result.status == "succeeded"
    assert received == [_CANARY]
    assert store == {reference.removeprefix(_SECRET_SCHEME): _CANARY}
    history_text = _history_text(history)
    report_text = json.dumps([report.model_dump(mode="json") for report in reports])
    assert _CANARY not in history_text
    assert _CANARY not in report_text
    assert reference in history_text
    assert reference in report_text


@pytest.mark.asyncio(loop_scope="session")
async def test_password_reset_template_keeps_secret_out_of_normal_notification(
    temporal_env: WorkflowEnvironment, monkeypatch: pytest.MonkeyPatch
) -> None:
    body = json.loads(
        (Path(__file__).resolve().parents[3] / "templates" / "password-reset.json").read_text()
    )
    delivered: list[str] = []

    async def set_password(_ctx: ActionContext, parsed: BaseModel) -> _SetPasswordOutput:
        inp = _SetPasswordInput.model_validate(parsed)
        assert inp.password == _FORM_CANARY
        return _SetPasswordOutput(address=inp.address, credentials=1)

    async def send(_ctx: ActionContext, parsed: BaseModel) -> _DeliveredOutput:
        delivered.append(_DeliveredInput.model_validate(parsed).body)
        return _DeliveredOutput(delivered=True)

    store = {"reset-form-password": _FORM_CANARY}
    _patch_actions(
        monkeypatch,
        {
            "mail.set_password": ActionSpec(
                "mail.set_password", _SetPasswordInput, _SetPasswordOutput, set_password
            ),
            "notify.send_message": ActionSpec(
                "notify.send_message", _DeliveredInput, _DeliveredOutput, send
            ),
        },
        store,
    )
    variables = {
        "mail_source": "mail-source",
        "mail": "jdoe@example.test",
        "new_password": "secret://reset-form-password",
        "notify_source": "notify-source",
        "delivery_to": "manager@example.test",
    }

    result, history, reports = await _run(
        temporal_env, _request(Graph.model_validate(body), variables)
    )

    assert result.status == "succeeded"
    assert delivered == ["Mailbox: jdoe@example.test"]
    assert _FORM_CANARY not in delivered[0]
    assert _FORM_CANARY not in _history_text(history)
    assert _FORM_CANARY not in json.dumps([report.model_dump(mode="json") for report in reports])


@pytest.mark.asyncio(loop_scope="session")
async def test_source_credential_resolves_at_usage_and_stays_out_of_history(
    temporal_env: WorkflowEnvironment, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Секрет источника — только ссылка до вызова; значение не едет историей.

    Каталожный шаг передает UUID источника; воркер резолвит его в конфигурацию
    внутри activity, а пароль — через ``ctx.secret`` уже в обработчике. Поэтому
    ни значение секрета, ни конфигурация источника (хост) не появляются ни в
    истории Temporal, ни в отчетах шага; UUID источника появляется.
    """
    usage: list[str] = []

    async def consume(ctx: ActionContext, parsed: BaseModel) -> _SourceConsumeOut:
        inp = _SourceConsumeIn.model_validate(parsed)
        secret = await ctx.secret(inp.source.password_ref)
        usage.append(secret.get_secret_value())
        return _SourceConsumeOut(accepted=True)

    store = {"source-bind-secret": _CANARY}
    source_id = catalog_source_id("corp-ldap")
    sources = {
        source_id: {"host": "ldap.internal.example.com", "password_ref": "source-bind-secret"}
    }
    _patch_actions(
        monkeypatch,
        {
            "test.source-consume": ActionSpec(
                "test.source-consume", _SourceConsumeIn, _SourceConsumeOut, consume
            )
        },
        store,
        sources=sources,
    )
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "consume",
            "nodes": [
                {
                    "id": "consume",
                    "type": "action",
                    "action": "test.source-consume",
                    "inputs": {"source": "{{ form.source }}", "address": "jdoe@example.com"},
                },
            ],
            "edges": [{"from": "consume", "to": None}],
        }
    )

    result, history, reports = await _run(temporal_env, _request(graph, {"source": source_id}))

    assert result.status == "succeeded"
    assert usage == [_CANARY]
    history_text = _history_text(history)
    report_text = json.dumps([report.model_dump(mode="json") for report in reports])
    assert _CANARY not in history_text
    assert _CANARY not in report_text
    # Конфигурация источника (хост) собирается внутри activity и в историю не едет.
    assert "ldap.internal.example.com" not in history_text
    # UUID источника - обычная переменная запуска: она в истории есть.
    assert source_id in history_text


@pytest.mark.asyncio(loop_scope="session")
async def test_a_secret_through_set_reaches_the_handler_but_not_the_history(
    temporal_env: WorkflowEnvironment, monkeypatch: pytest.MonkeyPatch
) -> None:
    """URM-128: ``set`` несёт ссылку, а не значение, до вызова действия.

    Значение приходит воркеру уже ссылкой ``secret://…`` (её заводит API).
    Узел ``set`` рендерит ``{{ form.password }}`` в ``vars.stored`` и обязан
    пронести ссылку в трассу, а не разрешить её: разрешение — только
    ``execute_action`` перед обработчиком. Обработчик получает значение,
    история и отчёты — только ссылку.
    """
    received: list[str] = []

    async def consume(_ctx: ActionContext, parsed: BaseModel) -> _DeliveredOutput:
        received.append(_PasswordInput.model_validate(parsed).password)
        return _DeliveredOutput(delivered=True)

    store = {"form-set-password": _FORM_CANARY}
    _patch_actions(
        monkeypatch,
        {"test.consume": ActionSpec("test.consume", _PasswordInput, _DeliveredOutput, consume)},
        store,
    )
    graph = Graph.model_validate(
        {
            "schema_version": 1,
            "start": "assign",
            "nodes": [
                {"id": "assign", "type": "set", "values": {"stored": "{{ form.password }}"}},
                {
                    "id": "consume",
                    "type": "action",
                    "action": "test.consume",
                    "inputs": {"password": "{{ vars.stored }}"},
                },
            ],
            "edges": [
                {"from": "assign", "to": "consume"},
                {"from": "consume", "to": None},
            ],
        }
    )

    reference = _SECRET_SCHEME + "form-set-password"
    result, history, reports = await _run(temporal_env, _request(graph, {"password": reference}))

    assert result.status == "succeeded"
    assert received == [_FORM_CANARY]
    set_step = next(step for step in result.trace if step.node_id == "assign")
    assert set_step.inputs == {"stored": reference}, "set must carry the reference, not the value"
    history_text = _history_text(history)
    report_text = json.dumps([report.model_dump(mode="json") for report in reports])
    assert _FORM_CANARY not in history_text
    assert _FORM_CANARY not in report_text
    assert reference in history_text
    assert "[redacted]" in report_text
