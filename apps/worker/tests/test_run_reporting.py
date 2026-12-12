"""``internal_api.report_run``: точный запрос к ``POST /internal/runs`` и
типизированная ошибка на неудачу, плюс activity, которая этот вызов несёт.
"""

from __future__ import annotations

import json
from datetime import UTC, datetime

import httpx
import pytest

from urm_worker.config import WorkerConfig
from urm_worker.internal_api import (
    JournalOpenError,
    RunReportingError,
    report_run,
    report_run_steps,
    report_step_logs,
)
from urm_worker.run_contract import (
    RunReport,
    RunStep,
    RunStepsReport,
    StepLogBatch,
    StepLogLine,
    StepLogStream,
)
from urm_worker.run_reporting import RunReportingActivities

SOURCE_ID = "11111111-2222-4333-8444-555555555555"


def _report() -> RunReport:
    return RunReport(
        temporal_workflow_id="workflow-1",
        temporal_run_id="run-1",
        workflow_type="urm.sync-source",
        source_id=SOURCE_ID,
        status="running",
        started_at=datetime(2026, 1, 1, tzinfo=UTC),
    )


def _steps_report() -> RunStepsReport:
    return RunStepsReport(
        temporal_run_id="run-1",
        steps=[
            RunStep(
                name="urm.load-source",
                node_id="urm.load-source",
                status="succeeded",
                started_at=datetime(2026, 1, 1, tzinfo=UTC),
                finished_at=datetime(2026, 1, 1, 0, 0, 5, tzinfo=UTC),
                detail="directory.ldap",
            )
        ],
    )


@pytest.mark.asyncio
async def test_report_posts_the_exact_method_path_and_body() -> None:
    seen: dict[str, object] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["method"] = request.method
        seen["url"] = str(request.url)
        seen["auth"] = request.headers.get("authorization")
        seen["body"] = json.loads(request.content)
        return httpx.Response(200, json={"id": "uuid", "status": "running"})

    await report_run(
        _report(),
        api_url="http://api.internal:8090",
        internal_token="my-token",
        transport=httpx.MockTransport(handler),
    )

    assert seen["method"] == "POST"
    assert seen["url"] == "http://api.internal:8090/internal/runs"
    assert seen["auth"] == "Bearer my-token"
    assert seen["body"] == {
        "temporal_workflow_id": "workflow-1",
        "temporal_run_id": "run-1",
        "workflow_type": "urm.sync-source",
        "source_id": SOURCE_ID,
        "status": "running",
        "started_at": "2026-01-01T00:00:00Z",
        "finished_at": None,
        "error": None,
        "is_dry_run": False,
        "template_name": None,
        "template_revision": None,
        "template_run_request_id": None,
        "schedule_id": None,
    }


@pytest.mark.asyncio
async def test_a_non_2xx_response_raises_a_typed_error() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(500, text="internal error")

    report = _report()
    transport = httpx.MockTransport(handler)
    with pytest.raises(RunReportingError):
        await report_run(
            report, api_url="http://api.internal", internal_token="tok", transport=transport
        )


@pytest.mark.asyncio
async def test_template_report_transports_request_and_revision() -> None:
    request_id = "11111111-1111-4111-8111-111111111111"
    revision = 2
    report = _report().model_copy(
        update={
            "workflow_type": "urm.run-template",
            "temporal_workflow_id": f"template-run-{request_id}",
            "source_id": None,
            "template_run_request_id": request_id,
            "template_name": "process",
            "template_revision": revision,
        }
    )
    bodies: list[dict[str, object]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        bodies.append(json.loads(request.content))
        return httpx.Response(200, json={})

    await report_run(
        report,
        api_url="http://api.internal",
        internal_token="test-only",
        transport=httpx.MockTransport(handler),
    )

    assert bodies[0]["template_run_request_id"] == request_id
    assert bodies[0]["template_revision"] == revision
    assert "actor_id" not in bodies[0]


@pytest.mark.parametrize(
    "missing", ["template_run_request_id", "template_name", "template_revision"]
)
def test_template_report_requires_complete_request_provenance(missing: str) -> None:
    payload = _report().model_dump(mode="json")
    payload.update(
        workflow_type="urm.run-template",
        template_run_request_id="11111111-1111-4111-8111-111111111111",
        template_name="process",
        template_revision=2,
    )
    payload.pop(missing)
    with pytest.raises(ValueError, match="complete request provenance"):
        RunReport.model_validate(payload)


@pytest.mark.asyncio
async def test_a_network_failure_raises_a_typed_error() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("connection refused", request=request)

    report = _report()
    transport = httpx.MockTransport(handler)
    with pytest.raises(RunReportingError):
        await report_run(
            report, api_url="http://api.internal", internal_token="tok", transport=transport
        )


@pytest.mark.asyncio
async def test_the_activity_refuses_to_report_without_an_internal_token() -> None:
    activities = RunReportingActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))
    report = _report()

    with pytest.raises(RuntimeError, match="URM_INTERNAL_WORKER_TOKEN"):
        await activities.report_run(report)


@pytest.mark.asyncio
async def test_step_report_posts_the_exact_method_path_and_body() -> None:
    calls: list[dict[str, object]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(
            {
                "method": request.method,
                "url": str(request.url),
                "auth": request.headers.get("authorization"),
                "body": json.loads(request.content),
            }
        )
        if request.url.path.endswith("/journal/open"):
            return httpx.Response(
                200,
                json={
                    "step_id": "11111111-1111-4111-8111-111111111111",
                    "attempt_id": "22222222-2222-4222-8222-222222222222",
                    "next_seq": 1,
                    "next_invocation": 1,
                    "artifact_bytes": 0,
                },
            )
        return httpx.Response(200, json={"status": "succeeded"})

    await report_run_steps(
        _steps_report(),
        api_url="http://api.internal:8090",
        internal_token="my-token",
        transport=httpx.MockTransport(handler),
    )

    assert [call["url"] for call in calls] == [
        "http://api.internal:8090/internal/runs/run-1/journal/open",
        "http://api.internal:8090/internal/journal/steps/"
        "11111111-1111-4111-8111-111111111111/attempts/1/close",
    ]
    assert all(call["method"] == "POST" for call in calls)
    assert all(call["auth"] == "Bearer my-token" for call in calls)
    assert calls[0]["body"] == {
        "node_id": "urm.load-source",
        "occurrence": 1,
        "phase": "execution",
        "name": "urm.load-source",
        "attempt": 1,
        "max_attempts": 1,
        "started_at": "2026-01-01T00:00:00Z",
        "detail": None,
        "inputs": None,
        "accepted_inputs": None,
    }
    assert calls[1]["body"] == {
        "status": "succeeded",
        "finished_at": "2026-01-01T00:00:05Z",
        "detail": "directory.ldap",
        "inputs": None,
        "outputs": None,
    }


@pytest.mark.asyncio
async def test_step_report_posts_inputs_and_outputs_when_present() -> None:
    bodies: list[dict[str, object]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        bodies.append(json.loads(request.content))
        if request.url.path.endswith("/journal/open"):
            return httpx.Response(
                200,
                json={
                    "step_id": "11111111-1111-4111-8111-111111111111",
                    "attempt_id": "22222222-2222-4222-8222-222222222222",
                    "next_seq": 1,
                    "next_invocation": 1,
                    "artifact_bytes": 0,
                },
            )
        return httpx.Response(200, json={"status": "succeeded"})

    report = RunStepsReport(
        temporal_run_id="run-1",
        steps=[
            RunStep(
                name="run-1:account",
                node_id="account",
                status="succeeded",
                started_at=datetime(2026, 1, 1, tzinfo=UTC),
                finished_at=datetime(2026, 1, 1, 0, 0, 5, tzinfo=UTC),
                detail="tests.account: account: jdoe",
                inputs={"login": "jdoe"},
                outputs={"account": "jdoe"},
            )
        ],
    )

    await report_run_steps(
        report,
        api_url="http://api.internal:8090",
        internal_token="my-token",
        transport=httpx.MockTransport(handler),
    )

    assert bodies[0]["inputs"] is None
    assert bodies[1] == {
        "status": "succeeded",
        "finished_at": "2026-01-01T00:00:05Z",
        "detail": "tests.account: account: jdoe",
        "inputs": {"login": "jdoe"},
        "outputs": {"account": "jdoe"},
    }


@pytest.mark.asyncio
async def test_a_non_2xx_step_report_raises_a_typed_error() -> None:
    def handler(_request: httpx.Request) -> httpx.Response:
        return httpx.Response(404, text="no run with this temporal_run_id")

    transport = httpx.MockTransport(handler)
    steps = _steps_report()
    with pytest.raises(JournalOpenError):
        await report_run_steps(
            steps,
            api_url="http://api.internal",
            internal_token="tok",
            transport=transport,
        )


@pytest.mark.asyncio
async def test_a_dry_run_identifier_stays_one_path_segment() -> None:
    """Идентификатор dry-run несёт ``/``; он обязан доехать до API одним
    сегментом (``%2F``), а не двумя — иначе шаг уходит на 404 (URM-110)."""
    seen: dict[str, str] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        seen["raw_path"] = request.url.raw_path.decode()
        return httpx.Response(
            200,
            json={
                "step_id": "s",
                "attempt_id": "a",
                "next_seq": 1,
                "next_invocation": 1,
                "artifact_bytes": 0,
            },
        )

    temporal_run_id = "dry-run/13d78dab-1c2e-4f3a-9b6d-0e5f7a8c9d10"
    await report_run_steps(
        RunStepsReport(
            temporal_run_id=temporal_run_id,
            steps=[
                RunStep(
                    name="snapshot",
                    node_id="snapshot",
                    status="running",
                    started_at=datetime(2026, 1, 1, tzinfo=UTC),
                )
            ],
        ),
        api_url="http://api.internal:8090",
        internal_token="my-token",
        transport=httpx.MockTransport(handler),
    )

    assert seen["raw_path"] == (
        "/internal/runs/dry-run%2F13d78dab-1c2e-4f3a-9b6d-0e5f7a8c9d10/journal/open"
    )


@pytest.mark.asyncio
@pytest.mark.parametrize("suppress_sensitive", [False, True])
@pytest.mark.parametrize(
    ("stream", "tool", "provider"),
    [
        ("log", None, None),
        ("stdout", "fixture.command", "directory.ldap"),
        ("stderr", "fixture.command", None),
    ],
)
async def test_step_logs_post_the_exact_path_and_body(
    stream: StepLogStream,
    tool: str | None,
    provider: str | None,
    suppress_sensitive: bool,
) -> None:
    """Путь адресует шаг UUID, тело несёт номер
    попытки и строки с их последовательностью."""
    seen: dict[str, object] = {}
    message = "[redacted]" if suppress_sensitive else "directory.ldap: попытка 1 не удалась"

    def handler(request: httpx.Request) -> httpx.Response:
        seen["method"] = request.method
        seen["raw_path"] = request.url.raw_path.decode()
        seen["body"] = json.loads(request.content)
        return httpx.Response(200, json={"accepted": 1, "last_seq": 1})

    await report_step_logs(
        "11111111-1111-4111-8111-111111111111",
        StepLogBatch(
            attempt=2,
            lines=[
                StepLogLine(
                    seq=1,
                    at=datetime(2026, 1, 1, 0, 0, 1, tzinfo=UTC),
                    level="warning",
                    message=message,
                    stream=stream,
                    tool=tool,
                    provider=provider,
                    suppress_sensitive=suppress_sensitive,
                )
            ],
        ),
        api_url="http://api.internal:8090",
        internal_token="my-token",
        transport=httpx.MockTransport(handler),
    )

    assert seen["method"] == "POST"
    assert seen["raw_path"] == ("/internal/journal/steps/11111111-1111-4111-8111-111111111111/logs")
    assert seen["body"] == {
        "attempt": 2,
        "lines": [
            {
                "seq": 1,
                "at": "2026-01-01T00:00:01Z",
                "level": "warning",
                "message": message,
                "stream": stream,
                "tool": tool,
                "provider": provider,
                "suppress_sensitive": suppress_sensitive,
            }
        ],
    }
