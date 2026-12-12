"""Метрики воркера: инструменты, интерсептор activity, OTLP-экспорт и runtime.

Тесты делят один провайдер на процесс — ``set_meter_provider`` ставится один
раз, — поэтому единственный тест без провайдера (проверка «без эндпоинта ничего
не ставится») идёт первым и не запрашивает фикстуру ``reader``.
"""

from __future__ import annotations

import threading
from collections.abc import Mapping
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import ClassVar

import pytest
from opentelemetry.sdk.metrics import MeterProvider
from opentelemetry.sdk.metrics.export import (
    Histogram,
    HistogramDataPoint,
    InMemoryMetricReader,
    Metric,
)
from pydantic import BaseModel
from temporalio import activity
from temporalio.runtime import OpenTelemetryConfig, OpenTelemetryMetricTemporality
from temporalio.worker import ActivityInboundInterceptor, ExecuteActivityInput

from urm_worker import metrics
from urm_worker.metrics import MetricsInterceptor
from urm_worker.plugins.actions import ActionSpec
from urm_worker.plugins.context import ActionContext, Secret, SecretRef

PLUGIN_ACTION = "probe.write"
ACTIVITY_TYPE = "ReadDirectory"


def test_no_endpoint_installs_no_provider() -> None:
    assert metrics.configure_metrics({}) is False
    assert metrics.configure_metrics({metrics.ENDPOINT_ENV: "  "}) is False
    assert metrics.configure_metrics({metrics.METRICS_ENDPOINT_ENV: ""}) is False
    # Без провайдера сброс — no-op, а не ошибка.
    metrics.shutdown_metrics()


@pytest.fixture(scope="module")
def reader() -> InMemoryMetricReader:
    memory = InMemoryMetricReader()
    assert metrics.configure_metrics({}, metric_reader=memory) is True
    return memory


def _metrics_data(reader: InMemoryMetricReader) -> list[Metric]:
    data = reader.get_metrics_data()
    assert data is not None, "провайдер не отдал ни одной метрики"
    return [
        metric
        for resource_metrics in data.resource_metrics
        for scope in resource_metrics.scope_metrics
        for metric in scope.metrics
    ]


def _metric(reader: InMemoryMetricReader, name: str) -> Metric:
    for metric in _metrics_data(reader):
        if metric.name == name:
            return metric
    raise AssertionError(f"{name} не записана")


def _histogram_points(reader: InMemoryMetricReader, name: str) -> list[HistogramDataPoint]:
    metric = _metric(reader, name)
    assert isinstance(metric.data, Histogram), f"{name} не гистограмма"
    return list(metric.data.data_points)


def _counts_by_attributes(
    reader: InMemoryMetricReader, name: str
) -> dict[tuple[tuple[str, str], ...], int]:
    counts: dict[tuple[tuple[str, str], ...], int] = {}
    for point in _histogram_points(reader, name):
        attributes = point.attributes or {}
        counts[tuple(sorted((key, str(value)) for key, value in attributes.items()))] = point.count
    return counts


@pytest.mark.parametrize(
    ("raw", "expected"),
    [
        (
            {metrics.METRICS_ENDPOINT_ENV: "http://collector:4318/v1/metrics"},
            "http://collector:4318/v1/metrics",
        ),
        ({metrics.ENDPOINT_ENV: "http://collector:4318"}, "http://collector:4318/v1/metrics"),
        ({metrics.ENDPOINT_ENV: "http://collector:4318/"}, "http://collector:4318/v1/metrics"),
        (
            {
                metrics.ENDPOINT_ENV: "http://generic:4318",
                metrics.METRICS_ENDPOINT_ENV: "http://specific:4318/v1/metrics",
            },
            "http://specific:4318/v1/metrics",
        ),
        ({}, None),
        ({metrics.ENDPOINT_ENV: " "}, None),
    ],
)
def test_metrics_endpoint_prefers_the_signal_variable(
    raw: dict[str, str], expected: str | None
) -> None:
    assert metrics.metrics_endpoint(raw) == expected


def test_activity_and_plugin_histograms_carry_closed_set_attributes(
    reader: InMemoryMetricReader,
) -> None:
    metrics.record_activity_duration(ACTIVITY_TYPE, 1.5, outcome="ok")
    metrics.record_plugin_duration(PLUGIN_ACTION, 2.5, outcome="error")

    activity_metrics = _metric(reader, metrics.ACTIVITY_DURATION)
    assert activity_metrics.unit == "s"
    (activity_point,) = _histogram_points(reader, metrics.ACTIVITY_DURATION)
    assert activity_point.attributes == {"activity.type": ACTIVITY_TYPE, "outcome": "ok"}
    assert activity_point.sum == pytest.approx(1.5)
    assert activity_point.count == 1
    assert list(activity_point.explicit_bounds) == list(metrics.DURATION_BUCKETS)

    plugin_metrics = _metric(reader, metrics.PLUGIN_DURATION)
    assert plugin_metrics.unit == "s"
    (plugin_point,) = _histogram_points(reader, metrics.PLUGIN_DURATION)
    assert plugin_point.attributes == {"plugin.action": PLUGIN_ACTION, "outcome": "error"}
    assert plugin_point.sum == pytest.approx(2.5)
    assert list(plugin_point.explicit_bounds) == list(metrics.DURATION_BUCKETS)


@activity.defn(name=ACTIVITY_TYPE)
async def _probe() -> str:
    return "done"


class _Terminal(ActivityInboundInterceptor):
    """Конец цепочки: возвращает результат или падает по требованию теста."""

    def __init__(self, *, failing: bool) -> None:
        # Цепочка кончается на этом интерсепторе: делегировать некому, поэтому
        # следующим объявлен он сам — переопределённый ``execute_activity``
        # ``next`` не вызывает.
        super().__init__(self)
        self._failing = failing

    async def execute_activity(self, input: ExecuteActivityInput) -> object:
        assert input.args == []
        if self._failing:
            raise ValueError("boom")
        return "done"


def _execute() -> ExecuteActivityInput:
    return ExecuteActivityInput(fn=_probe, args=[], executor=None, headers={})


@pytest.mark.asyncio(loop_scope="session")
async def test_interceptor_records_ok_and_error_activities(
    reader: InMemoryMetricReader,
) -> None:
    before = _counts_by_attributes(reader, metrics.ACTIVITY_DURATION)

    inbound = MetricsInterceptor().intercept_activity(_Terminal(failing=False))
    assert await inbound.execute_activity(_execute()) == "done"
    failing = MetricsInterceptor().intercept_activity(_Terminal(failing=True))
    execute = _execute()
    with pytest.raises(ValueError, match="boom"):
        await failing.execute_activity(execute)

    after = _counts_by_attributes(reader, metrics.ACTIVITY_DURATION)
    ok_key = (("activity.type", ACTIVITY_TYPE), ("outcome", "ok"))
    error_key = (("activity.type", ACTIVITY_TYPE), ("outcome", "error"))
    assert after[ok_key] == before.get(ok_key, 0) + 1
    assert after[error_key] == before.get(error_key, 0) + 1


class _ProbeInput(BaseModel):
    value: str


class _ProbeOutput(BaseModel):
    value: str


async def _resolver(_ref: SecretRef) -> Secret:
    return Secret("unused")


async def _write(_ctx: ActionContext, parsed: BaseModel) -> BaseModel:
    return _ProbeOutput(value=parsed.model_dump()["value"])


async def _fail(_ctx: ActionContext, _parsed: BaseModel) -> BaseModel:
    raise RuntimeError("plugin failure")


@pytest.mark.asyncio(loop_scope="session")
async def test_plugin_invoke_records_the_action_name_and_outcome(
    reader: InMemoryMetricReader,
) -> None:
    before = _counts_by_attributes(reader, metrics.PLUGIN_DURATION)
    ok_key = (("outcome", "ok"), ("plugin.action", PLUGIN_ACTION))
    error_key = (("outcome", "error"), ("plugin.action", PLUGIN_ACTION))

    spec = ActionSpec(
        name=PLUGIN_ACTION,
        inputs=_ProbeInput,
        outputs=_ProbeOutput,
        handler=_write,
    )
    result = await spec.invoke(ActionContext(secret_resolver=_resolver), {"value": "kept"})
    assert isinstance(result, _ProbeOutput)

    failing = ActionSpec(
        name=PLUGIN_ACTION,
        inputs=_ProbeInput,
        outputs=_ProbeOutput,
        handler=_fail,
    )
    action_context = ActionContext(secret_resolver=_resolver)
    with pytest.raises(RuntimeError, match="plugin failure"):
        await failing.invoke(action_context, {"value": "kept"})

    after = _counts_by_attributes(reader, metrics.PLUGIN_DURATION)
    assert after[ok_key] == before.get(ok_key, 0) + 1
    assert after[error_key] == before.get(error_key, 0) + 1


class _Receiver(BaseHTTPRequestHandler):
    received: ClassVar[list[tuple[str, bytes, str]]] = []

    def do_POST(self) -> None:
        length = int(self.headers.get("content-length", "0"))
        body = self.rfile.read(length)
        self.received.append((self.path, body, self.headers.get("content-type", "")))
        self.send_response(200)
        self.end_headers()

    def log_message(self, format: str, *args: object) -> None:
        """Молчать: тело запроса и порт в лог теста не нужны."""


def test_the_otlp_exporter_posts_to_the_metrics_path(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(_Receiver, "received", [])
    server = ThreadingHTTPServer(("127.0.0.1", 0), _Receiver)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    provider = None
    try:
        port = server.server_address[1]
        endpoint = metrics.metrics_endpoint({metrics.ENDPOINT_ENV: f"http://127.0.0.1:{port}"})
        assert endpoint == f"http://127.0.0.1:{port}/v1/metrics"

        reader = metrics.build_metric_reader(endpoint)
        provider = MeterProvider(metric_readers=[reader])
        histogram = provider.get_meter("test").create_histogram(metrics.ACTIVITY_DURATION, unit="s")
        histogram.record(1.25, {"activity.type": ACTIVITY_TYPE, "outcome": "ok"})
        assert reader.force_flush()
    finally:
        if provider is not None:
            provider.shutdown()
        server.shutdown()
        thread.join(timeout=10)
        server.server_close()

    (path, body, content_type) = _Receiver.received[0]
    assert path == "/v1/metrics"
    assert content_type.startswith("application/x-protobuf")
    assert metrics.ACTIVITY_DURATION.encode() in body


def test_without_an_endpoint_no_runtime_is_created() -> None:
    assert metrics.temporal_metrics_config({}) is None
    assert metrics.temporal_runtime({}) is None
    assert metrics.temporal_runtime({metrics.ENDPOINT_ENV: " "}) is None


def test_temporal_runtime_configures_durations_and_prefix() -> None:
    config = metrics.temporal_metrics_config({metrics.ENDPOINT_ENV: "http://collector:4318"})

    assert config is not None
    assert config.metric_prefix == "temporal_"
    assert config.global_tags["service.name"] == "urm-worker"
    assert config.global_tags["deployment.environment"] == "unknown"
    assert config.attach_service_name is False
    telemetry = config.metrics
    assert isinstance(telemetry, OpenTelemetryConfig)
    assert telemetry.url == "http://collector:4318/v1/metrics"
    assert telemetry.http is True
    assert telemetry.metric_temporality is OpenTelemetryMetricTemporality.CUMULATIVE
    assert telemetry.durations_as_seconds is True


def test_a_named_activity_keeps_its_declared_type() -> None:
    assert metrics._activity_type(_probe) == ACTIVITY_TYPE


def test_an_undeclared_callable_falls_back_to_its_name() -> None:
    def plain_activity() -> None:
        return None

    assert metrics._activity_type(plain_activity) == "plain_activity"


def test_the_resource_names_the_service_and_the_environment() -> None:
    resource = metrics._resource({metrics.ENVIRONMENT_ENV: "staging"})
    attributes: Mapping[str, object] = dict(resource.attributes)
    assert attributes["service.name"] == "urm-worker"
    assert attributes["deployment.environment"] == "staging"
