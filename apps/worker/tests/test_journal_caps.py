"""A reconnect consumes the existing per-attempt budget, never a fresh cap."""

import pytest

from urm_worker.step_logs import MAX_LINES, StepLogCollector
from urm_worker.tool_results import MAX_RESULTS, ToolResultCapError, ToolResultCollector


def test_last_durable_log_slot_is_reserved_once_after_reconnect() -> None:
    collector = StepLogCollector(seq_offset=MAX_LINES - 1)
    collector.append(message="last real message")
    collector.append(message="must not become ordinal 201")
    lines = collector.lines()
    assert [line.seq for line in lines] == [MAX_LINES]
    assert lines[0].level == "warning"
    assert lines[0].message == "Вывод обрезан: достигнут предел строк журнала"


def test_exhausted_log_budget_never_renumbers_or_reopens_slots() -> None:
    collector = StepLogCollector(seq_offset=MAX_LINES)
    collector.append(message="no remaining slots")
    assert collector.lines() == []


def test_tool_reservation_keeps_the_absolute_cap_after_reconnect() -> None:
    collector = ToolResultCollector(attempt=3, invocation_offset=MAX_RESULTS - 1)
    assert collector.reserve() == MAX_RESULTS
    with pytest.raises(ToolResultCapError):
        collector.reserve()


def test_exhausted_tool_budget_refuses_before_a_new_invocation() -> None:
    collector = ToolResultCollector(attempt=3, invocation_offset=MAX_RESULTS)
    with pytest.raises(ToolResultCapError):
        collector.reserve()


@pytest.mark.parametrize("offset", [-1, MAX_RESULTS + 1, True])
def test_invalid_durable_tool_offset_is_not_silently_clamped(offset: int) -> None:
    with pytest.raises(ValueError, match="invocation_offset"):
        ToolResultCollector(attempt=1, invocation_offset=offset)


@pytest.mark.parametrize("offset", [-1, MAX_LINES + 1, True])
def test_invalid_durable_log_offset_is_not_silently_clamped(offset: int) -> None:
    with pytest.raises(ValueError, match="seq_offset"):
        StepLogCollector(seq_offset=offset)
