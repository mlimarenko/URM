"""EffectPhase: pre-effect / dispatched / commit / abort classification."""

from __future__ import annotations

import asyncio
import threading

import pytest
from urm_directory_ldap.adws_create import AdwsError
from urm_directory_ldap.effect_phase import EffectPhase, run_effect, run_effect_async

from urm_worker.plugins.resources import ResourceError


def _raise(failure: BaseException) -> None:
    raise failure


@pytest.mark.parametrize(
    ("failure", "expected"),
    [
        (ResourceError("invalid_secret"), "conflict"),
        (ResourceError("permission_denied"), "conflict"),
        (ResourceError("unsupported"), "unsupported"),
        (AdwsError("permission_denied", stage="auth", effect_possible=False), "conflict"),
        (AdwsError("unsupported", stage="upgrade", effect_possible=False), "unsupported"),
        (AdwsError("effect_unknown", stage="protocol", effect_possible=True), "effect_unknown"),
    ],
)
def test_pre_effect_failures_are_definite(failure: BaseException, expected: str) -> None:
    with pytest.raises((ResourceError, AdwsError)) as raised:
        run_effect(lambda _phase: _raise(failure))
    assert isinstance(raised.value, (ResourceError, AdwsError))
    assert raised.value.code == expected


@pytest.mark.parametrize(
    ("mark", "expected"),
    [
        ("dispatched", "effect_unknown"),
        ("abort", "conflict"),
        ("committed", "effect_unknown"),
    ],
)
def test_native_failures_follow_the_phase(mark: str, expected: str) -> None:
    def action(phase: EffectPhase) -> None:
        if mark in {"dispatched", "abort", "committed"}:
            phase.mark_dispatched()
        if mark == "abort":
            phase.mark_abort_proven()
        if mark == "committed":
            phase.mark_committed()
        raise ResourceError("invalid_secret")

    with pytest.raises(ResourceError) as raised:
        run_effect(action)
    assert raised.value.code == expected


def test_abort_code_unsupported_is_preserved() -> None:
    def action(phase: EffectPhase) -> None:
        phase.mark_dispatched()
        phase.mark_abort_proven("unsupported")
        raise ResourceError("invalid_secret")

    with pytest.raises(ResourceError) as raised:
        run_effect(action)
    assert raised.value.code == "unsupported"


def test_cancellation_is_only_re_raised_without_dispatch() -> None:
    with pytest.raises(asyncio.CancelledError):
        run_effect(lambda _phase: _raise(asyncio.CancelledError()))

    def dispatched(phase: EffectPhase) -> None:
        phase.mark_dispatched()
        raise asyncio.CancelledError

    with pytest.raises(ResourceError) as raised:
        run_effect(dispatched)
    assert raised.value.code == "effect_unknown"

    def aborted(phase: EffectPhase) -> None:
        phase.mark_dispatched()
        phase.mark_abort_proven()
        raise asyncio.CancelledError

    with pytest.raises(ResourceError) as raised:
        run_effect(aborted)
    assert raised.value.code == "conflict"


@pytest.mark.asyncio
async def test_async_owner_joins_a_worker_that_dispatches_during_cancellation() -> None:
    entered, release = threading.Event(), threading.Event()
    phase_seen: list[EffectPhase] = []

    def worker(phase: EffectPhase) -> None:
        phase_seen.append(phase)
        entered.set()
        assert release.wait(5)
        phase.mark_dispatched()
        raise ResourceError("invalid_secret")

    task = asyncio.create_task(run_effect_async(lambda phase: asyncio.to_thread(worker, phase)))
    assert await asyncio.to_thread(entered.wait, 5)
    task.cancel()
    release.set()
    with pytest.raises(ResourceError) as raised:
        await task
    assert raised.value.code == "effect_unknown"
    assert phase_seen
    assert phase_seen[0].dispatched


@pytest.mark.asyncio
async def test_async_owner_re_raises_cancellation_for_a_joined_pre_effect_worker() -> None:
    entered, release = threading.Event(), threading.Event()

    def worker(_phase: EffectPhase) -> None:
        entered.set()
        assert release.wait(5)
        raise ResourceError("permission_denied")

    task = asyncio.create_task(run_effect_async(lambda phase: asyncio.to_thread(worker, phase)))
    assert await asyncio.to_thread(entered.wait, 5)
    task.cancel()
    release.set()
    with pytest.raises(asyncio.CancelledError):
        await task


@pytest.mark.asyncio
async def test_join_task_cancelled_before_dispatch_re_raises() -> None:
    entered, release = threading.Event(), threading.Event()

    def worker(_phase: EffectPhase) -> None:
        entered.set()
        assert release.wait(5)
        raise asyncio.CancelledError

    task = asyncio.create_task(run_effect_async(lambda phase: asyncio.to_thread(worker, phase)))
    assert await asyncio.to_thread(entered.wait, 5)
    task.cancel()
    release.set()
    with pytest.raises(asyncio.CancelledError):
        await task
