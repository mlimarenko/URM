"""One phase-aware owner for native effects that can be cancelled.

Create and move share this owner. A phase records whether the operation has
left this process and whether its commit request has been sent; the generic
operation runtime (`resource_operations._apply`) treats only ``conflict`` and
``unsupported`` as definite pre-effect failures, so classification must be
explicit:

* pre-effect -> definite ``unsupported`` (capability) or ``conflict``
  (credential, ACL, parent state, transport);
* after dispatch, before commit -> ``conflict`` only for a proven whole-
  transaction abort, otherwise ``effect_unknown``;
* after the commit request is sent -> ``effect_unknown`` unless the operation
  completed with a known successful end and immutable readback (normal return);
* a parsed non-zero end is not proof by itself: the caller marks
  ``abort_proven`` only when the RFC response proves that nothing committed.

``asyncio.to_thread`` cannot stop its thread. On cancellation the owner joins
the shielded future for a bounded time; while the thread may still send (or the
join times out) the outcome is conservative ``effect_unknown``. Cancellation is
re-raised only when the joined thread never dispatched.

Create uses ``mark_dispatched`` only. Move uses ``mark_committed`` after a
successful end plus immutable readback; the commit request is not tracked as a
separate phase.
"""

from __future__ import annotations

import asyncio
import threading
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field

from ldap3.core.exceptions import (
    LDAPExceptionError,
    LDAPInsufficientAccessRightsResult,
    LDAPInvalidCredentialsResult,
    LDAPOperationResult,
    LDAPResponseTimeoutError,
    LDAPSocketOpenError,
    LDAPTimeLimitExceededResult,
)

from urm_directory_ldap.adws_create import AdwsError
from urm_worker.plugins.resources import ResourceError, ResourceErrorCode

#: Backend invocation is bounded (transport timeout 15 s); the join is a
#: cancellation barrier, not a retry or a sleep.
_CANCEL_JOIN_SECONDS = 20.0
_PRE_EFFECT_LDAP = (
    LDAPInvalidCredentialsResult,
    LDAPInsufficientAccessRightsResult,
    LDAPSocketOpenError,
    LDAPResponseTimeoutError,
    LDAPTimeLimitExceededResult,
    LDAPOperationResult,
    LDAPExceptionError,
    TimeoutError,
    OSError,
)
_DEFINITE: frozenset[ResourceErrorCode] = frozenset({"conflict", "unsupported", "effect_unknown"})


@dataclass
class EffectPhase:
    """Thread-safe native-effect phase."""

    _dispatched: threading.Event = field(default_factory=threading.Event)
    _abort_proven: threading.Event = field(default_factory=threading.Event)
    _abort_code: ResourceErrorCode = "conflict"
    _committed: threading.Event = field(default_factory=threading.Event)

    @property
    def dispatched(self) -> bool:
        return self._dispatched.is_set()

    @property
    def abort_proven(self) -> bool:
        return self._abort_proven.is_set()

    @property
    def committed(self) -> bool:
        return self._committed.is_set()

    def mark_dispatched(self) -> None:
        """Called immediately before the creating/renaming frame sendall."""
        self._dispatched.set()

    @property
    def abort_code(self) -> ResourceErrorCode | None:
        return self._abort_code if self._abort_proven.is_set() else None

    def mark_abort_proven(self, code: ResourceErrorCode = "conflict") -> None:
        """Called only when the RFC response proves the whole transaction aborted.

        ``code`` keeps the owning refusal vocabulary (capability -> unsupported,
        credential/ACL/state -> conflict).
        """
        self._abort_code = code
        self._abort_proven.set()

    def mark_committed(self) -> None:
        """Called after a successful end and immutable readback."""
        self._committed.set()


def _definite(code: ResourceErrorCode) -> ResourceErrorCode:
    if code in _DEFINITE:
        return code
    # Credential, ACL, parent state and transport are pre-effect refusals; the
    # shared classifier accepts them as definite only under ``conflict``.
    return "conflict"


def _pre_effect_failure(
    failure: BaseException,
    map_pre_effect: Callable[[BaseException], ResourceErrorCode | None] | None,
) -> BaseException:
    if map_pre_effect is not None:
        mapped = map_pre_effect(failure)
        if mapped is not None:
            return ResourceError(_definite(mapped))
    if isinstance(failure, AdwsError):
        if failure.effect_possible or failure.code == "effect_unknown":
            return ResourceError("effect_unknown")
        return ResourceError("unsupported" if failure.code == "unsupported" else "conflict")
    if isinstance(failure, ResourceError):
        return ResourceError(_definite(failure.code))
    if isinstance(failure, _PRE_EFFECT_LDAP):
        return ResourceError("conflict")
    return failure


def _failure(  # noqa: PLR0911 - one branch per phase
    phase: EffectPhase,
    failure: BaseException,
    map_pre_effect: Callable[[BaseException], ResourceErrorCode | None] | None = None,
) -> BaseException:
    if isinstance(failure, asyncio.CancelledError):
        if not phase.dispatched:
            # The joined thread never sent the operation: cancellation is safe.
            return failure
        if phase.committed:
            return ResourceError("effect_unknown")
        if phase.abort_code is not None:
            return ResourceError(phase.abort_code)
        return ResourceError("effect_unknown")
    if phase.committed:
        # The effect happened but the result is unusable; never re-run.
        return ResourceError("effect_unknown")
    if phase.abort_code is not None:
        return ResourceError(phase.abort_code)
    if not phase.dispatched:
        return _pre_effect_failure(failure, map_pre_effect)
    # Dispatched (and possibly commit-sent) without a proof of abort/success.
    return ResourceError("effect_unknown")


def run_effect[T](
    action: Callable[[EffectPhase], T],
    *,
    map_pre_effect: Callable[[BaseException], ResourceErrorCode | None] | None = None,
) -> T:
    """Run one synchronous native effect; classify failures by phase."""
    phase = EffectPhase()
    try:
        return action(phase)
    except BaseException as failure:
        raise _failure(phase, failure, map_pre_effect) from None


async def _join_cancelled[T](task: asyncio.Future[T]) -> None:
    """Join a live effect after cancellation; a timeout keeps it unknown.

    Returns only once the joined future is settled, so the caller may trust the
    phase the worker thread recorded.
    """
    if task.done():
        return
    try:
        await asyncio.wait_for(asyncio.shield(task), timeout=_CANCEL_JOIN_SECONDS)
    except TimeoutError:
        # The worker may still send: unknown is the safe outcome.
        raise ResourceError("effect_unknown") from None
    except asyncio.CancelledError:
        # A repeated outer cancellation while the task is still live:
        # the thread may still send, so keep the conservative outcome.
        if not task.done():
            raise ResourceError("effect_unknown") from None
    except BaseException:
        pass


async def run_effect_async[T](
    action: Callable[[EffectPhase], Awaitable[T]],
    *,
    map_pre_effect: Callable[[BaseException], ResourceErrorCode | None] | None = None,
) -> T:
    """Run one native effect and own its phase across the worker future.

    The action receives exactly this phase and must pass it to the thread that
    sends the operation and its commit. Cancellation resolves only after the
    shielded future is joined (bounded) or provably never dispatched.
    """
    phase = EffectPhase()
    task: asyncio.Future[T] = asyncio.ensure_future(action(phase))
    try:
        return await asyncio.shield(task)
    except asyncio.CancelledError:
        await _join_cancelled(task)
        if not phase.dispatched:
            # Fully joined and provably never sent: cancellation is safe. This
            # also covers a shield task that ended with CancelledError itself.
            raise
        outcome = _failure(phase, asyncio.CancelledError(), map_pre_effect)
        if isinstance(outcome, asyncio.CancelledError):
            raise
        raise outcome from None
    except BaseException as failure:
        raise _failure(phase, failure, map_pre_effect) from None
