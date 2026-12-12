"""Real late-form activities over mocked HTTP, executed and replayed by Temporal."""

from __future__ import annotations

import asyncio
import json
import secrets
import uuid
from collections.abc import Callable
from datetime import timedelta
from typing import Any

import httpx
import pytest
import test_form_activities as form_http
from temporalio.client import WorkflowHistory
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import Replayer, Worker
from test_run_form import _request, _sequential_request

from urm_worker.config import WorkerConfig
from urm_worker.graph import Graph
from urm_worker.run_reporting import RunReportingActivities
from urm_worker.run_template import RunTemplate
from urm_worker.template_activities import TemplateActivities
from urm_worker.template_contract import (
    CatalogFormOrigin,
    LaunchFormSchema,
    PinnedExecutionManifest,
    RunTemplateResult,
)
from urm_worker.temporal import DATA_CONVERTER

# Re-export the owning activity tests' fixtures rather than duplicating the HTTP transport.
worker_config = form_http.config
install_transport = form_http.install_http


class _FormHTTP:
    """API boundary authority and private vault; no fake form activities."""

    def __init__(self, request_id: str, schema: dict[str, Any]) -> None:
        self.request_id = request_id
        self.wait_id = str(uuid.uuid4())
        self.step_id = str(uuid.uuid4())
        self.canary = secrets.token_hex(24)
        self.reference = "secret://" + str(uuid.uuid4())
        self.vault = {self.reference: self.canary}
        self.answer = LaunchFormSchema.model_validate(schema).validate_variables(
            {"count": 7, "password": self.reference}
        )
        self.state = form_http._state(
            self.wait_id,
            step_id=self.step_id,
            node_id="ask",
            schema=schema,
            status="waiting",
            revision=1,
            delivery_revision=0,
            values=None,
        )
        self.opened = asyncio.Event()
        self.states = {"ask": self.state}
        self.open_events = {"ask": self.opened}
        self.calls: list[tuple[str, str, dict[str, Any] | None]] = []
        self.reports: list[dict[str, Any]] = []

    def __call__(self, request: httpx.Request) -> httpx.Response:
        path = request.url.path
        payload = json.loads(request.content) if request.content else None
        self.calls.append((request.method, path, payload))
        if path == "/internal/runs":
            assert payload is not None
            self.reports.append(payload)
            for state in self.states.values():
                state.update(
                    temporal_workflow_id=payload["temporal_workflow_id"],
                    temporal_run_id=payload["temporal_run_id"],
                )
            return httpx.Response(204)
        if path.endswith("/journal/open"):
            assert path == f"/internal/runs/{self.state['temporal_run_id']}/journal/open"
            assert payload is not None
            self.state = self.states[payload["node_id"]]
            assert payload["phase"] == "execution"
            assert payload["attempt"] == 1
            assert payload["max_attempts"] is None
            assert payload["inputs"] is None
            return httpx.Response(
                200,
                json={
                    "step_id": self.state["step_id"],
                    "attempt_id": str(uuid.uuid4()),
                    "next_seq": 1,
                    "next_invocation": 1,
                    "artifact_bytes": 0,
                },
            )
        if path.endswith("/forms/open"):
            assert path == f"/internal/runs/{self.state['temporal_run_id']}/forms/open"
            assert payload == {"step_id": self.state["step_id"], "attempt": 1, "initial_values": {}}
            self.open_events[self.state["node_id"]].set()
            return httpx.Response(200, json=self.state)
        for state in self.states.values():
            if path == f"/internal/run-forms/{state['wait_id']}":
                assert request.method == "GET"
                return httpx.Response(200, json=state)
            if path == f"/internal/run-forms/{state['wait_id']}/complete":
                assert payload == {"revision": 2, "checks": []}
                assert state["status"] == "submitted"
                state.update(status="cleared", revision=3, outcome="completed")
                return httpx.Response(200, json=state)
        if path == f"/internal/template-runs/{self.request_id}/finished":
            assert payload is not None
            assert payload["status"] == "succeeded"
            return httpx.Response(204)
        raise AssertionError(f"unexpected internal HTTP boundary: {request.method} {path}")

    def verify_outcome(self, result: RunTemplateResult, outcome: str) -> None:
        assert result.status == ("succeeded" if outcome == "completed" else "failed")
        paths = [path for _method, path, _payload in self.calls]
        assert sum(path.endswith("/forms/open") for path in paths) == 1
        assert sum(path.endswith("/journal/open") for path in paths) == 1
        assert f"/internal/run-forms/{self.wait_id}" in paths
        completions = sum(path.endswith("/complete") for path in paths)
        assert completions == (1 if outcome == "completed" else 0)
        assert not any(path.endswith("/close") for path in paths)
        if outcome == "completed":
            assert result.trace[0].outputs == self.answer
            # End terminates the walk without emitting a trace entry.
            assert [step.node_id for step in result.trace] == ["ask", "use"]
            assert result.trace[1].inputs == {"count": 7, "credential": self.reference}
            assert [report["status"] for report in self.reports] == ["running", "succeeded"]
        else:
            assert result.trace[0].detail == outcome
            assert [report["status"] for report in self.reports] == ["running"]
            assert not any(path.endswith("/finished") for path in paths)
        assert self.vault == {self.reference: self.canary}

    def verify_history(self, history: WorkflowHistory, caplog: pytest.LogCaptureFixture) -> None:
        assert all(
            self.canary.encode() not in event.SerializeToString() for event in history.events
        )
        assert self.canary not in caplog.text
        signals = [
            event.workflow_execution_signaled_event_attributes
            for event in history.events
            if event.HasField("workflow_execution_signaled_event_attributes")
        ]
        assert len(signals) == 1
        assert signals[0].signal_name == "form_changed"
        decoded = DATA_CONVERTER.payload_converter.from_payloads(list(signals[0].input.payloads))
        assert decoded == [{"wait_id": self.wait_id, "revision": 2}]


@pytest.mark.asyncio(loop_scope="session")
@pytest.mark.parametrize(
    "scenario",
    [
        pytest.param((defaults, form_kind, outcome), id=f"{defaults}-{form_kind}-{outcome}")
        for defaults in (False, True)
        for form_kind in ("inline", "catalog")
        for outcome in ("completed", "timeout", "authorization_denied")
    ],
)
async def test_real_form_http_activities_execute_without_plaintext_and_replay(
    temporal_env: WorkflowEnvironment,
    worker_config: WorkerConfig,
    install_transport: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    caplog: pytest.LogCaptureFixture,
    scenario: tuple[bool, str, str],
) -> None:
    defaults, form_kind, outcome = scenario
    request = _request()
    graph = request.snapshot.graph.model_dump(by_alias=True)
    schema = graph["nodes"][0]["form"]["schema"]
    if defaults:
        schema["properties"]["count"].update(default=0, minimum=0)
        schema["properties"].update(
            enabled={"type": "boolean", "title": "Enabled", "default": False},
            ratio={"type": "number", "title": "Ratio", "default": 0.5, "minimum": 0, "maximum": 1},
            choice={
                "type": "string",
                "title": "Choice",
                "default": "",
                "enum": ["", "item"],
                "minLength": 0,
                "maxLength": 5,
            },
            email={
                "type": "string",
                "title": "Email",
                "format": "email",
                "default": "workflow@example.org",
            },
            date={"type": "string", "title": "Date", "format": "date", "default": "2026-10-07"},
        )
    if form_kind == "catalog":
        graph["nodes"][0]["form"] = {"kind": "catalog", "name": "pinned-form"}
    graph["nodes"][1] = {
        "id": "use",
        "type": "set",
        "values": {
            "count": "{{ steps.ask.output.count }}",
            "credential": "{{ steps.ask.output.password }}",
        },
    }
    request.snapshot.graph = Graph.model_validate(graph)
    manifest = request.snapshot.execution_manifest
    assert isinstance(manifest, PinnedExecutionManifest)
    manifest.actions = []
    manifest.late_forms["ask"] = schema
    if form_kind == "catalog":
        manifest.late_form_origins["ask"] = CatalogFormOrigin(
            kind="catalog", name="pinned-form", revision=1
        )
    api = _FormHTTP(request.id, manifest.late_forms["ask"])
    install_transport(api)
    forms = TemplateActivities(worker_config)
    reporting = RunReportingActivities(worker_config)
    task_queue = str(uuid.uuid4())
    async with Worker(
        temporal_env.client,
        task_queue=task_queue,
        workflows=[RunTemplate],
        activities=[
            reporting.report_run,
            forms.open_run_form,
            forms.get_run_form,
            forms.complete_run_form,
            forms.finish_template_run,
        ],
    ):
        handle = await temporal_env.client.start_workflow(
            RunTemplate.run, request, id=str(uuid.uuid4()), task_queue=task_queue
        )
        await asyncio.wait_for(api.opened.wait(), timeout=10)
        if outcome == "completed":
            api.state.update(status="submitted", revision=2, values=api.answer)
        else:
            api.state.update(status="cleared", revision=2, outcome=outcome)
        await handle.signal("form_changed", {"wait_id": api.wait_id, "revision": 2})
        result = await asyncio.wait_for(handle.result(), timeout=20)
    api.verify_outcome(result, outcome)
    history = await handle.fetch_history()
    api.verify_history(history, caplog)
    await Replayer(workflows=[RunTemplate], data_converter=DATA_CONVERTER).replay_workflow(history)


@pytest.mark.asyncio(loop_scope="session")
async def test_two_forms_retain_first_answer_and_second_wait_across_worker_restart(
    temporal_env: WorkflowEnvironment,
    worker_config: WorkerConfig,
    install_transport: Callable[[Callable[[httpx.Request], httpx.Response]], None],
    caplog: pytest.LogCaptureFixture,
) -> None:
    request = _sequential_request()
    manifest = request.snapshot.execution_manifest
    assert isinstance(manifest, PinnedExecutionManifest)
    api = _FormHTTP(request.id, manifest.late_forms["ask"])
    second_wait = str(uuid.uuid4())
    api.states["ask_b"] = form_http._state(
        second_wait,
        step_id=str(uuid.uuid4()),
        node_id="ask_b",
        schema=manifest.late_forms["ask_b"],
        status="waiting",
        revision=1,
        delivery_revision=0,
        values=None,
    )
    api.open_events["ask_b"] = asyncio.Event()
    install_transport(api)
    forms = TemplateActivities(worker_config)
    reporting = RunReportingActivities(worker_config)
    task_queue = str(uuid.uuid4())

    def worker() -> Worker:
        return Worker(
            temporal_env.client,
            task_queue=task_queue,
            workflows=[RunTemplate],
            activities=[
                reporting.report_run,
                forms.open_run_form,
                forms.get_run_form,
                forms.complete_run_form,
                forms.finish_template_run,
            ],
            sticky_queue_schedule_to_start_timeout=timedelta(seconds=1),
            max_cached_workflows=0,
        )

    async with worker():
        handle = await temporal_env.client.start_workflow(
            RunTemplate.run,
            request,
            id=str(uuid.uuid4()),
            task_queue=task_queue,
        )
        await asyncio.wait_for(api.opened.wait(), timeout=10)
        api.states["ask"].update(status="submitted", revision=2, values=api.answer)
        await handle.signal("form_changed", {"wait_id": api.wait_id, "revision": 2})
        await asyncio.wait_for(api.open_events["ask_b"].wait(), timeout=10)
    # The authority survives this fresh worker; no activity is allowed to reopen A or B.
    first_answer = dict(api.states["ask"]["values"])
    expected_identity = (handle.id, handle.first_execution_run_id, second_wait)
    assert api.states["ask"]["status"] == "cleared"
    assert api.states["ask_b"]["status"] == "waiting"
    async with worker():
        api.states["ask_b"].update(
            status="submitted", revision=2, values={"enabled": False, "groups": ["one", "two"]}
        )
        await handle.signal("form_changed", {"wait_id": second_wait, "revision": 2})
        result = await asyncio.wait_for(handle.result(), timeout=20)
    actual_identity = (handle.id, handle.first_execution_run_id, api.states["ask_b"]["wait_id"])
    assert actual_identity == expected_identity
    assert api.states["ask"]["values"] == first_answer
    assert result.status == "succeeded"
    assert [step.node_id for step in result.trace] == ["ask", "ask_b", "use"]
    assert result.trace[2].inputs == {
        "count": 7,
        "credential": api.reference,
        "enabled": False,
        "groups": ["one", "two"],
    }
    paths = [path for _, path, _ in api.calls]
    assert sum(path.endswith("/forms/open") for path in paths) == len(api.states)
    assert sum(path.endswith("/complete") for path in paths) == len(api.states)
    assert sum(path.endswith("/finished") for path in paths) == 1
    history = await handle.fetch_history()
    assert all(api.canary.encode() not in event.SerializeToString() for event in history.events)
    assert api.canary not in caplog.text
    await Replayer(workflows=[RunTemplate], data_converter=DATA_CONVERTER).replay_workflow(history)
