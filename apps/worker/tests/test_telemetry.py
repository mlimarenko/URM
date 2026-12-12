from __future__ import annotations

import json
import logging
from collections.abc import Iterator

import pytest
from opentelemetry import propagate, trace
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

from urm_worker import telemetry
from urm_worker.logging import JsonFormatter
from urm_worker.template_contract import TemplateRunRequest

TRACE_ID = "4bf92f3577b34da6a3ce929d0e0e4736"
TRACEPARENT = f"00-{TRACE_ID}-00f067aa0ba902b7-01"
HALF = 0.5


@pytest.fixture(scope="module", autouse=True)
def exporter() -> Iterator[InMemorySpanExporter]:
    # The global tracer provider can only be installed once per process, so the
    # in-memory provider must exist before any test calls
    # ``configure_telemetry``; that call then leaves this provider in place.
    memory = InMemorySpanExporter()
    provider = TracerProvider()
    provider.add_span_processor(SimpleSpanProcessor(memory))
    trace.set_tracer_provider(provider)
    telemetry.configure_telemetry({})
    yield memory
    telemetry.shutdown_telemetry()


def _record() -> logging.LogRecord:
    return logging.LogRecord("urm_worker.test", logging.INFO, __file__, 1, "msg", None, None)


def test_disabled_config_exports_nothing_but_keeps_propagation() -> None:
    assert telemetry.configure_telemetry({}) is False
    assert telemetry.configure_telemetry({telemetry.ENDPOINT_ENV: "  "}) is False
    assert telemetry.parent_context(TRACEPARENT) is not None
    telemetry.shutdown_telemetry()


@pytest.mark.parametrize(
    ("raw", "expected"),
    [(None, 0.10), ("", 0.10), ("0", 0.0), ("1", 1.0), ("0.5", HALF), ("1.5", 0.10)],
)
def test_sample_ratio_accepts_unit_interval(raw: str | None, expected: float) -> None:
    assert telemetry.parse_sample_ratio(raw) == expected


@pytest.mark.parametrize("raw", ["abc", "-0.1", "nan", "inf"])
def test_invalid_sample_ratio_falls_back_with_one_warning(
    raw: str, caplog: pytest.LogCaptureFixture
) -> None:
    with caplog.at_level(logging.WARNING, logger="urm_worker.telemetry"):
        assert telemetry.parse_sample_ratio(raw) == telemetry.DEFAULT_SAMPLE_RATIO
    assert len(caplog.records) == 1


def test_traces_endpoint_prefers_traces_specific_variable() -> None:
    env = {telemetry.ENDPOINT_ENV: "http://a", telemetry.TRACES_ENDPOINT_ENV: "http://b"}
    assert telemetry.traces_endpoint(env) == "http://b"
    assert telemetry.traces_endpoint({telemetry.ENDPOINT_ENV: "http://a"}) == "http://a"


def test_log_record_carries_ids_only_inside_a_valid_span(exporter: InMemorySpanExporter) -> None:
    del exporter
    assert "trace_id" not in json.loads(JsonFormatter().format(_record()))
    with telemetry.span("unit") as current:
        payload = json.loads(JsonFormatter().format(_record()))
        context = current.get_span_context()
    assert payload["trace_id"] == format(context.trace_id, "032x")
    assert payload["span_id"] == format(context.span_id, "016x")


def test_traceparent_continues_the_stored_trace(exporter: InMemorySpanExporter) -> None:
    exporter.clear()
    with telemetry.span("template_run.start", context=telemetry.parent_context(TRACEPARENT)):
        pass
    (finished,) = exporter.get_finished_spans()
    assert finished.context is not None
    assert format(finished.context.trace_id, "032x") == TRACE_ID
    assert finished.parent is not None
    assert format(finished.parent.span_id, "016x") == "00f067aa0ba902b7"


def test_null_traceparent_starts_a_root_trace(exporter: InMemorySpanExporter) -> None:
    exporter.clear()
    assert telemetry.parent_context(None) is None
    with telemetry.span("template_run.start", context=telemetry.parent_context(None)):
        pass
    (finished,) = exporter.get_finished_spans()
    assert finished.parent is None


def test_span_records_exception(exporter: InMemorySpanExporter) -> None:
    exporter.clear()
    with pytest.raises(ValueError, match="boom"), telemetry.span("failing"):
        raise ValueError("boom")
    (finished,) = exporter.get_finished_spans()
    assert [event.name for event in finished.events] == ["exception"]
    assert not finished.status.is_ok


def test_current_span_injects_the_w3c_traceparent() -> None:
    with telemetry.span("internal.call") as current:
        span_context = current.get_span_context()
        carrier: dict[str, str] = {}
        propagate.inject(carrier)

    version, trace_id, span_id, flags = carrier["traceparent"].split("-")
    assert version == "00"
    assert trace_id == format(span_context.trace_id, "032x")
    assert span_id == format(span_context.span_id, "016x")
    assert int(flags, 16) & 0x01, "the injected trace is sampled"


def test_template_run_request_declares_optional_traceparent() -> None:
    field = TemplateRunRequest.model_fields["traceparent"]
    assert field.default is None
    assert not field.is_required()
    assert TemplateRunRequest.model_config["extra"] == "forbid"
