from __future__ import annotations

import asyncio
import base64
import os
import sys
import threading
from collections.abc import Sequence
from dataclasses import replace
from datetime import UTC, datetime
from pathlib import Path

import pytest

from urm_worker.internal_api import ToolResultCleanupGoneError
from urm_worker.plugins import ActionContext, Secret, SecretRef, ToolArtifact, tools
from urm_worker.plugins.artifacts import ArtifactRecord, capture_artifacts
from urm_worker.plugins.tools import ToolLaunchError, ToolLine, ToolResultRecord
from urm_worker.run_contract import (
    MAX_ATTEMPT_ARTIFACT_BYTES,
    MAX_TOOL_ARTIFACT_BYTES,
    MAX_TOOL_ARTIFACTS,
    CapturedToolArtifact,
    ToolResultBatch,
    UnavailableToolArtifact,
)
from urm_worker.tool_results import DELIVERY_ATTEMPTS, ToolResultCollector

POSTS_WITH_ONE_RETRY = 2
DRAINS_WITH_CANCELLATION = 2


async def resolver(_ref: SecretRef) -> Secret:
    return Secret("unused")


def context(collector: ToolResultCollector) -> ActionContext:
    return ActionContext(
        secret_resolver=resolver,
        tool_log_writer=lambda _line: None,
        tool_redactor=lambda text: text,
        tool_result_sink=collector,
    )


def record(invocation: int, artifacts: Sequence[ArtifactRecord]) -> ToolResultRecord:
    now = datetime.now(tz=UTC)
    return ToolResultRecord(
        invocation=invocation,
        tool="fixture",
        started_at=now,
        finished_at=now,
        outcome="completed",
        exit_code=0,
        artifacts=tuple(artifacts),
    )


@pytest.mark.asyncio
async def test_binary_file_capture_and_network_retry_do_not_repeat_the_tool(tmp_path: Path) -> None:
    batches: list[ToolResultBatch] = []

    async def post(batch: ToolResultBatch) -> None:
        batches.append(batch)
        if len(batches) == 1:
            raise ConnectionError

    collector = ToolResultCollector(attempt=1, post=post)
    ctx = context(collector)
    result = await ctx.run_tool(
        [
            sys.executable,
            "-c",
            "from pathlib import Path; "
            "Path('report.bin').write_bytes(bytes(range(256))); "
            "p=Path('effects'); p.write_text(p.read_text()+'x' if p.exists() else 'x')",
        ],
        tool="fixture",
        timeout_seconds=5,
        cwd=tmp_path,
        artifacts=[ToolArtifact(name="Отчёт.bin", path=Path("report.bin"))],
    )
    await collector.aclose()
    assert result.exit_code == 0
    assert (tmp_path / "effects").read_text() == "x"
    assert batches[0] == batches[1]
    artifact = batches[-1].results[0].artifacts[0]
    assert isinstance(artifact, CapturedToolArtifact)
    assert base64.b64decode(artifact.content_base64) == bytes(range(256))
    assert str(tmp_path) not in batches[-1].model_dump_json()
    assert "Отчёт.bin" not in repr(artifact)
    assert not collector.delivery_incomplete


@pytest.mark.parametrize("kind", ["missing", "symlink", "fifo", "directory", "large", "empty"])
def test_files_are_bounded_regular_and_never_partial(tmp_path: Path, kind: str) -> None:
    path = tmp_path / "report"
    reason = None
    if kind == "symlink":
        target = tmp_path / "target"
        target.write_bytes(b"private")
        path.symlink_to(target)
        reason = "not_regular"
    elif kind == "fifo":
        os.mkfifo(path)
        reason = "not_regular"
    elif kind == "directory":
        path.mkdir()
        reason = "not_regular"
    elif kind == "large":
        path.write_bytes(b"x" * (MAX_TOOL_ARTIFACT_BYTES + 1))
        reason = "too_large"
    elif kind == "empty":
        path.touch()
    else:
        reason = "not_found"
    captured = capture_artifacts([ToolArtifact(name="report", path=path)], None)[0]
    assert captured.reason == reason
    assert captured.content == (b"" if reason is None else None)


def test_exact_file_limit_and_known_secrets_are_checked_in_bytes_and_names(tmp_path: Path) -> None:
    path = tmp_path / "file"
    path.write_bytes(b"x" * MAX_TOOL_ARTIFACT_BYTES)
    artifact = ToolArtifact(name="report.bin", path=path)
    assert capture_artifacts([artifact], None)[0].content == path.read_bytes()
    secret = "synthetic-ключ"
    path.write_bytes(b"\x00\xff" + secret.encode() + b"\x00")
    captured = capture_artifacts([artifact], lambda: [secret])[0]
    assert captured.reason == "sensitive_content"
    assert captured.content is None
    named = capture_artifacts([replace(artifact, name=secret)], lambda: [secret])[0]
    assert named.name == "Артефакт"
    assert secret not in repr(named)


@pytest.mark.asyncio
async def test_attempt_budget_resumes_from_durable_bytes_without_losing_output() -> None:
    batches: list[ToolResultBatch] = []

    async def post(batch: ToolResultBatch) -> None:
        batches.append(batch)

    collector = ToolResultCollector(
        attempt=1,
        post=post,
        artifact_bytes=MAX_ATTEMPT_ARTIFACT_BYTES - 1,
    )
    collector(record(collector.reserve(), [ArtifactRecord(name="fits", content=b"x")]))
    collector(record(collector.reserve(), [ArtifactRecord(name="excess", content=b"y")]))
    await collector.aclose()
    first, second = batches[0].results
    assert isinstance(first.artifacts[0], CapturedToolArtifact)
    assert isinstance(second.artifacts[0], UnavailableToolArtifact)
    assert second.artifacts[0].reason == "attempt_limit"
    assert second.outcome == "completed"


@pytest.mark.asyncio
async def test_later_secret_resolution_is_rechecked_before_delivery() -> None:
    secrets: list[str] = []
    batches: list[ToolResultBatch] = []

    async def post(batch: ToolResultBatch) -> None:
        batches.append(batch)

    collector = ToolResultCollector(attempt=1, post=post, sensitive_values=lambda: secrets)
    collector(record(1, [ArtifactRecord(name="report", content=b"synthetic-secret")]))
    secrets.append("synthetic-secret")
    await collector.aclose()
    artifact = batches[0].results[0].artifacts[0]
    assert isinstance(artifact, UnavailableToolArtifact)
    assert artifact.reason == "sensitive_content"
    assert "synthetic-secret" not in batches[0].model_dump_json()


@pytest.mark.asyncio
async def test_cleanup_is_terminal_for_artifact_delivery() -> None:
    calls = 0

    async def post(_batch: ToolResultBatch) -> None:
        nonlocal calls
        calls += 1
        raise ToolResultCleanupGoneError

    collector = ToolResultCollector(attempt=1, post=post)
    collector(record(1, [ArtifactRecord(name="report", content=b"data")]))
    await collector.aclose()
    await collector.aclose()
    assert calls == 1
    assert collector.discarded_by_cleanup


@pytest.mark.asyncio
@pytest.mark.parametrize("secret_location", ["artifact", "stdout", "stderr", "name"])
async def test_every_physical_post_rechecks_secrets_resolved_during_a_network_failure(
    secret_location: str,
) -> None:
    secrets: list[str] = []
    calls: list[ToolResultBatch] = []
    canary = "late-network-canary"

    async def post(batch: ToolResultBatch) -> None:
        calls.append(batch.model_copy(deep=True))
        if len(calls) == 1:
            secrets.append(canary)
            raise ConnectionError("response unavailable")
        assert canary not in batch.model_dump_json(), "a retry must not publish a now-known secret"
        for item in batch.results:
            for artifact in item.artifacts:
                if isinstance(artifact, CapturedToolArtifact):
                    assert canary.encode() not in base64.b64decode(artifact.content_base64)

    collector = ToolResultCollector(attempt=1, post=post, sensitive_values=lambda: secrets)
    artifact = ArtifactRecord(
        name=canary if secret_location == "name" else "report",
        content=canary.encode() if secret_location == "artifact" else b"safe",
    )
    initial = record(collector.reserve(), [artifact])
    if secret_location == "stdout":
        initial = replace(initial, stdout=canary)
    elif secret_location == "stderr":
        initial = replace(initial, stderr=canary)
    collector(initial)
    await collector.aclose()
    assert len(calls) == POSTS_WITH_ONE_RETRY
    assert not collector.delivery_incomplete
    retry = calls[-1].results[0]
    assert retry.stdout == retry.stderr == ""
    assert retry.redaction_gap
    assert retry.suppress_sensitive
    assert isinstance(retry.artifacts[0], UnavailableToolArtifact)
    assert retry.artifacts[0].reason == "sensitive_content"


@pytest.mark.asyncio
@pytest.mark.parametrize("secret_location", ["artifact", "stdout", "stderr", "name", "truncation"])
async def test_lost_responses_then_late_secret_suppresses_accepted_content_and_delivers_tail(
    secret_location: str,
) -> None:
    secrets: list[str] = []
    failed = asyncio.Event()
    stored: dict[int, ToolResultBatch] = {}
    calls = 0
    canary = "late-ambiguous-canary"

    async def post(batch: ToolResultBatch) -> None:
        nonlocal calls
        calls += 1
        for item in batch.results:
            previous = stored.get(item.invocation)
            if previous and previous.results[0] != item and not item.suppress_sensitive:
                raise RuntimeError("immutable invocation conflict")
            stored[item.invocation] = ToolResultBatch(
                attempt=1, results=[item.model_copy(deep=True)]
            )
        if calls <= DELIVERY_ATTEMPTS:
            if calls == DELIVERY_ATTEMPTS:
                failed.set()
            raise ConnectionError("committed response lost")

    collector = ToolResultCollector(
        attempt=1, post=post, sensitive_values=lambda: secrets, batch_size=1
    )
    artifact = ArtifactRecord(
        name=canary if secret_location == "name" else "report",
        content=canary.encode() if secret_location == "artifact" else b"safe",
    )
    initial = record(collector.reserve(), [artifact])
    if secret_location == "stdout":
        initial = replace(initial, stdout=canary)
    elif secret_location == "stderr":
        initial = replace(initial, stderr=canary)
    elif secret_location == "truncation":
        canary = "z"
        initial = replace(initial, stdout=canary * (64 * 1024))
    collector(initial)
    await asyncio.wait_for(failed.wait(), timeout=5)
    secrets.append(canary)
    collector(record(collector.reserve(), [ArtifactRecord(name="tail", content=b"safe")]))
    await collector.aclose()
    assert set(stored) == {1, 2}, "ambiguous acceptance must not block new results"
    assert not collector.delivery_incomplete
    suppressed = stored[1].results[0]
    assert suppressed.suppress_sensitive
    assert suppressed.stdout == suppressed.stderr == ""
    assert not suppressed.stdout_truncated, "suppression preserves submitted flags"
    assert suppressed.artifacts[0].state == "unavailable"


@pytest.mark.asyncio
async def test_a_failed_safety_snapshot_on_retry_is_irreversible_and_does_not_fail_the_effect() -> (
    None
):
    calls: list[ToolResultBatch] = []
    safety_broken = False

    def sensitive_values() -> Sequence[str]:
        if safety_broken:
            raise RuntimeError("private resolver failure")
        return ()

    async def post(batch: ToolResultBatch) -> None:
        nonlocal safety_broken
        calls.append(batch.model_copy(deep=True))
        if len(calls) == 1:
            safety_broken = True
            raise ConnectionError
        safety_broken = False

    collector = ToolResultCollector(attempt=1, post=post, sensitive_values=sensitive_values)
    collector(record(collector.reserve(), [ArtifactRecord(name="report", content=b"private")]))
    await collector.aclose()
    assert len(calls) == POSTS_WITH_ONE_RETRY
    assert calls[-1].results[0].suppress_sensitive
    assert not collector.delivery_incomplete
    assert collector._payload(collector._records[0]).suppress_sensitive


@pytest.mark.asyncio
async def test_artifact_cap_is_checked_before_the_effect(tmp_path: Path) -> None:
    ctx = context(ToolResultCollector(attempt=1))
    artifact = ToolArtifact(name="file", path=tmp_path / "file")
    with pytest.raises(ValueError, match="at most 4"):
        await ctx.run_tool(
            [sys.executable, "-c", "from pathlib import Path; Path('effect').touch()"],
            tool="fixture",
            cwd=tmp_path,
            timeout_seconds=5,
            artifacts=[artifact] * (MAX_TOOL_ARTIFACTS + 1),
        )
    assert not (tmp_path / "effect").exists()


@pytest.mark.parametrize("invalid_path", ["report\x00.bin", "report\ud800.bin"])
def test_artifact_constructor_rejects_an_invalid_filesystem_path(invalid_path: str) -> None:
    path = Path(invalid_path)
    with pytest.raises(ValueError, match="artifact path"):
        ToolArtifact(name="report", path=path)


@pytest.mark.parametrize("invalid_path", ["report\x00.bin", "report\ud800.bin"])
@pytest.mark.asyncio
async def test_invalid_filesystem_path_is_rejected_before_the_effect(
    tmp_path: Path,
    invalid_path: str,
) -> None:
    ctx = context(ToolResultCollector(attempt=1))
    artifact = ToolArtifact(name="report", path=tmp_path / "report")
    # Seed a damaged declaration that normal construction cannot produce.
    # The execution boundary must validate it again before starting the command.
    object.__setattr__(artifact, "path", Path(invalid_path))
    with pytest.raises(ValueError, match="artifact path"):
        await ctx.run_tool(
            [sys.executable, "-c", "from pathlib import Path; Path('effect').touch()"],
            tool="fixture",
            cwd=tmp_path,
            timeout_seconds=5,
            artifacts=[artifact],
        )
    assert not (tmp_path / "effect").exists()


@pytest.mark.asyncio
async def test_late_capture_failure_cannot_fail_a_completed_tool(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async def unavailable_thread(*_args: object) -> object:
        raise RuntimeError("private capture diagnostic")

    monkeypatch.setattr(asyncio, "to_thread", unavailable_thread)
    collector = ToolResultCollector(attempt=1)
    result = await context(collector).run_tool(
        [sys.executable, "-c", "from pathlib import Path; Path('effect').touch()"],
        tool="fixture",
        cwd=tmp_path,
        timeout_seconds=5,
        artifacts=[ToolArtifact(name="report", path=Path("report"))],
    )
    assert result.exit_code == 0
    assert (tmp_path / "effect").exists()
    assert result.artifacts[0].content is None
    assert result.artifacts[0].reason == "read_failed"


@pytest.mark.asyncio
async def test_cancellation_and_launch_failure_record_uncaptured_artifacts(tmp_path: Path) -> None:
    batches: list[ToolResultBatch] = []

    async def post(batch: ToolResultBatch) -> None:
        batches.append(batch)

    ready = asyncio.Event()

    def emit(_line: ToolLine) -> None:
        ready.set()

    collector = ToolResultCollector(attempt=1, post=post)
    ctx = context(collector)
    ctx.tool_log_writer = emit
    artifacts = [ToolArtifact(name="report", path=tmp_path / "report")]
    task = asyncio.create_task(
        ctx.run_tool(
            [
                sys.executable,
                "-c",
                "import asyncio; print('ready', flush=True); asyncio.run(asyncio.Event().wait())",
            ],
            tool="fixture",
            timeout_seconds=30,
            artifacts=artifacts,
        )
    )
    await asyncio.wait_for(ready.wait(), timeout=5)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    with pytest.raises(ToolLaunchError):
        await ctx.run_tool(
            [str(tmp_path / "absent")], tool="fixture", timeout_seconds=5, artifacts=artifacts
        )
    await collector.aclose()
    assert [r.outcome for r in batches[0].results] == ["canceled", "launch_failed"]
    assert all(isinstance(r.artifacts[0], UnavailableToolArtifact) for r in batches[0].results)


@pytest.mark.asyncio
@pytest.mark.parametrize("previous_drain_errors", [[], ["drain_timeout"]])
async def test_cancellation_during_file_capture_does_not_repeat_a_completed_effect(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    previous_drain_errors: list[str],
) -> None:
    started = asyncio.Event()
    release = threading.Event()
    finished = threading.Event()
    loop = asyncio.get_running_loop()
    batches: list[ToolResultBatch] = []
    join_readers = tools._join_readers
    drain_calls = 0

    async def drain(
        process: asyncio.subprocess.Process,
        readers: Sequence[asyncio.Task[None]],
        issues: list[str],
    ) -> None:
        nonlocal drain_calls
        drain_calls += 1
        await join_readers(process, readers, issues)
        # Seed the error already established before the artifact-capture await.
        if drain_calls == 1:
            issues.extend(previous_drain_errors)

    def capture(*_args: object) -> tuple[ArtifactRecord, ...]:
        loop.call_soon_threadsafe(started.set)
        try:
            assert release.wait(timeout=5), "test must release the file reader"
            return (ArtifactRecord(name="report", content=b"data"),)
        finally:
            finished.set()

    async def post(batch: ToolResultBatch) -> None:
        batches.append(batch)

    monkeypatch.setattr(tools, "capture_artifacts", capture)
    monkeypatch.setattr(tools, "_join_readers", drain)
    collector = ToolResultCollector(attempt=1, post=post)
    task = asyncio.create_task(
        context(collector).run_tool(
            [sys.executable, "-c", "from pathlib import Path; Path('effect').write_text('x')"],
            tool="fixture",
            cwd=tmp_path,
            timeout_seconds=5,
            artifacts=[ToolArtifact(name="report", path=Path("report"))],
        )
    )
    try:
        await asyncio.wait_for(started.wait(), timeout=5)
        assert (tmp_path / "effect").read_text() == "x"
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
    finally:
        release.set()
        if not task.done():
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        assert await asyncio.to_thread(finished.wait, 5), "no file-reader thread remains blocked"
    await collector.aclose()
    assert len(batches) == 1
    assert len(batches[0].results) == 1
    result = batches[0].results[0]
    assert result.outcome == "canceled"
    assert drain_calls == DRAINS_WITH_CANCELLATION
    assert result.capture_errors == previous_drain_errors
    assert isinstance(result.artifacts[0], UnavailableToolArtifact)
    assert result.artifacts[0].reason == "not_captured"
    assert (tmp_path / "effect").read_text() == "x"


@pytest.mark.asyncio
async def test_cancel_during_reader_cleanup_keeps_an_already_recorded_drain_timeout(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    reader_canceled = asyncio.Event()
    release_reader = asyncio.Event()
    pump = tools._pump
    batches: list[ToolResultBatch] = []

    async def delayed_reader(stream: asyncio.StreamReader, capture: tools._StreamCapture) -> None:
        await pump(stream, capture)
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            reader_canceled.set()
            await release_reader.wait()
            raise

    async def post(batch: ToolResultBatch) -> None:
        batches.append(batch)

    monkeypatch.setattr(tools, "_pump", delayed_reader)
    monkeypatch.setattr(tools, "DRAIN_DEADLINE_SECONDS", 0.01)
    monkeypatch.setattr(tools, "KILL_GRACE_SECONDS", 0.01)
    collector = ToolResultCollector(attempt=1, post=post)
    task = asyncio.create_task(
        context(collector).run_tool(
            [sys.executable, "-c", "print('retained partial output', flush=True)"],
            tool="fixture",
            timeout_seconds=5,
        )
    )
    try:
        # The join records drain_timeout before canceling and awaiting its readers.
        await asyncio.wait_for(reader_canceled.wait(), timeout=5)
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
    finally:
        release_reader.set()
        if not task.done():
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
    await collector.aclose()

    assert len(batches) == 1
    result = batches[0].results[0]
    assert result.outcome == "canceled"
    assert result.stdout == "retained partial output\n"
    assert result.capture_errors == ["drain_timeout"]
