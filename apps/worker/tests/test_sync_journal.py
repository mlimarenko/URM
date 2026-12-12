"""Source read activities persist masked output and actual retry metadata."""

import logging
import sys
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
from pydantic import BaseModel, SecretStr, ValidationError
from temporalio.exceptions import ApplicationError
from temporalio.testing import ActivityEnvironment

from urm_worker import sync
from urm_worker.config import WorkerConfig
from urm_worker.plugins import ActionContext, SecretRef, ToolArtifact
from urm_worker.run_contract import (
    MAX_ATTEMPT_ARTIFACT_BYTES,
    CapturedToolArtifact,
    StepLogBatch,
    ToolResultBatch,
    UnavailableToolArtifact,
)
from urm_worker.sync_contract import (
    READ_DIRECTORY_ACTIVITY,
    READ_MAILBOXES_ACTIVITY,
    SourceReadInput,
    SourceRecord,
)
from urm_worker.template_contract import (
    JournalAttemptClose,
    JournalStepOpen,
    JournalStepOpened,
    step_idempotency_token,
)


class Output(BaseModel):
    users: list[dict[str, Any]] = []
    groups: list[dict[str, Any]] = []
    mailboxes: list[dict[str, Any]] = []


async def _capture_source_tool(ctx: ActionContext, tmp_path: Path, canary: str) -> None:
    artifact_path = tmp_path / "report.bin"
    artifact_path.write_bytes(b"safe result")
    await ctx.run_tool(
        [sys.executable, "-c", "import os;print(os.environ['CANARY'])"],
        tool="proof.read",
        timeout_seconds=5,
        env={"CANARY": canary},
        artifacts=[ToolArtifact(name="report", path=artifact_path)],
    )


def _assert_source_tool_result(batch: ToolResultBatch, artifact_bytes: int) -> None:
    assert (batch.attempt, batch.results[0].invocation) == (2, 4)
    artifact = batch.results[0].artifacts[0]
    if artifact_bytes:
        assert isinstance(artifact, UnavailableToolArtifact)
        assert artifact.reason == "attempt_limit"
    else:
        assert isinstance(artifact, CapturedToolArtifact)


@pytest.mark.asyncio
@pytest.mark.parametrize("node", [READ_DIRECTORY_ACTIVITY, READ_MAILBOXES_ACTIVITY])
@pytest.mark.parametrize("fail", [False, True])
@pytest.mark.parametrize("artifact_bytes", [0, MAX_ATTEMPT_ARTIFACT_BYTES])
async def test_source_read_owns_its_phase_uuid_output_and_actual_attempt(
    monkeypatch: pytest.MonkeyPatch,
    node: str,
    fail: bool,
    artifact_bytes: int,
    tmp_path: Path,
) -> None:
    opens: list[JournalStepOpen] = []
    closes: list[JournalAttemptClose] = []
    logs: list[StepLogBatch] = []
    tools: list[ToolResultBatch] = []
    tokens: list[str] = []
    canary = "synthetic-secret-do-not-persist"

    async def opening(_run: str, payload: JournalStepOpen, **_kwargs: object) -> JournalStepOpened:
        opens.append(payload)
        return JournalStepOpened(
            step_id="source-step-uuid",
            attempt_id="attempt-uuid",
            next_seq=6,
            next_invocation=4,
            artifact_bytes=artifact_bytes,
        )

    async def closing(
        step: str, attempt: int, payload: JournalAttemptClose, **_kwargs: object
    ) -> None:
        assert (step, attempt) == ("source-step-uuid", 2)
        closes.append(payload)

    async def post_logs(step: str, payload: StepLogBatch, **_kwargs: object) -> None:
        assert step == "source-step-uuid"
        logs.append(payload)

    async def post_tools(step: str, payload: ToolResultBatch, **_kwargs: object) -> None:
        assert step == "source-step-uuid"
        tools.append(payload)

    async def resolve(_ref: SecretRef) -> SecretStr:
        return SecretStr(canary)

    async def invoke(ctx: ActionContext, _inputs: object) -> Output:
        secret = await ctx.secret(SecretRef("source-credential"))
        tokens.append(ctx.idempotency_key)
        logging.getLogger("proof.source").warning(
            "read with credential %s", secret.get_secret_value()
        )
        await _capture_source_tool(ctx, tmp_path, secret.get_secret_value())
        if fail:
            raise RuntimeError(canary)
        return Output()

    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "source-journal-fixture")
    monkeypatch.setattr(sync, "open_journal_step", opening)
    monkeypatch.setattr(sync, "close_journal_attempt", closing)
    monkeypatch.setattr(sync, "report_step_logs", post_logs)
    monkeypatch.setattr(sync, "report_step_tools", post_tools)
    monkeypatch.setattr(sync, "secret_resolver", lambda **_kwargs: resolve)
    monkeypatch.setattr(sync, "find_action", lambda _name: SimpleNamespace(invoke=invoke))
    env = ActivityEnvironment()
    env.info = replace(env.info, workflow_run_id="source-run", attempt=2, retry_policy=None)
    activities = sync.SyncActivities(WorkerConfig(health_listen="127.0.0.1:0"))
    request = SourceReadInput(
        source=SourceRecord(id="source", name="label:undo", kind="fixture.read"),
        node_id=node,
        max_attempts=3,
    )
    read = (
        activities.read_directory if node == READ_DIRECTORY_ACTIVITY else activities.read_mailboxes
    )
    if fail:
        with pytest.raises(RuntimeError):
            await env.run(read, request)
    else:
        await env.run(read, request)
    assert (opens[0].attempt, opens[0].max_attempts, opens[0].node_id) == (2, 3, node)
    assert (opens[0].name, opens[0].phase) == (node, "execution")
    assert closes[0].status == ("failed" if fail else "succeeded")
    assert closes[0].detail == ("RuntimeError" if fail else None)
    assert (logs[0].attempt, logs[0].lines[0].seq) == (2, 6)
    _assert_source_tool_result(tools[0], artifact_bytes)
    assert canary not in str([payload.model_dump() for payload in [*opens, *closes, *logs, *tools]])
    assert set(tokens) == {
        step_idempotency_token(temporal_run_id="source-run", node_id=node, phase="execution")
    }


def test_source_record_alone_is_not_an_executable_read_payload() -> None:
    source = SourceRecord(id="source", name="cannot-guess", kind="fixture")
    payload = source.model_dump()
    with pytest.raises(ValidationError, match=r"source|node_id|max_attempts"):
        SourceReadInput.model_validate(payload)


@pytest.mark.asyncio
async def test_wrong_source_node_refuses_before_handler_or_journal(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        sync, "find_action", lambda _name: pytest.fail("handler must not be resolved")
    )
    env = ActivityEnvironment()
    env.info = replace(env.info, workflow_run_id="source-run")
    actions = sync.SyncActivities(WorkerConfig(health_listen="127.0.0.1:0"))
    request = SourceReadInput(
        source=SourceRecord(id="source", name="cannot-guess", kind="fixture"),
        node_id="wrong-node",
        max_attempts=1,
    )
    with pytest.raises(ApplicationError) as raised:
        await env.run(actions.read_directory, request)
    assert raised.value.type == "JournalIdentityUnavailable"
    assert raised.value.non_retryable
