"""Метрики воркера: OTLP/HTTP-экспорт, длительность activity и действий плагина.

Экспорт включается только непустым эндпоинтом: без него провайдер не
устанавливается, а все инструменты ниже остаются no-op, поэтому стенд без
коллектора и тесты работают как раньше. Инструменты создаются при импорте
через глобальный API OTel: это прокси, которые привязываются к настоящему
провайдеру, когда :func:`configure_metrics` его ставит.

Ресурсные атрибуты и имена метрик — контракт с дашбордом и правилами алертов
(`docs/ru/operations.md`). Атрибуты принимают только значения из замкнутых множеств:
имя типа activity, имя действия плагина, ``ok``/``error`` — никогда значения
входов, секреты, адреса или идентификаторы пользователей.
"""

from __future__ import annotations

import logging
import os
import time
from collections.abc import Callable, Mapping
from importlib.metadata import PackageNotFoundError, version
from typing import Any, Final, Literal

from opentelemetry import metrics as otel_metrics
from opentelemetry.exporter.otlp.proto.http.metric_exporter import OTLPMetricExporter
from opentelemetry.sdk.metrics import MeterProvider
from opentelemetry.sdk.metrics.export import MetricReader, PeriodicExportingMetricReader
from opentelemetry.sdk.resources import Resource
from temporalio import activity
from temporalio.runtime import (
    OpenTelemetryConfig,
    OpenTelemetryMetricTemporality,
    Runtime,
    TelemetryConfig,
)
from temporalio.worker import ActivityInboundInterceptor, ExecuteActivityInput, Interceptor

_LOGGER = logging.getLogger(__name__)

SERVICE_NAME: Final = "urm-worker"
METRICS_ENDPOINT_ENV: Final = "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT"
ENDPOINT_ENV: Final = "OTEL_EXPORTER_OTLP_ENDPOINT"
ENVIRONMENT_ENV: Final = "URM_OTEL_ENVIRONMENT"
EXPORT_INTERVAL_SECONDS: Final = 15
TEMPORAL_METRIC_PREFIX: Final = "temporal_"
#: Границы корзин длительностей, секунды: от почти мгновенного HTTP-вызова до
#: десятиминутного шага. Новые корзины увеличивают число серий метрик.
DURATION_BUCKETS: Final = (0.1, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0)
ACTIVITY_DURATION: Final = "urm.worker.activity.duration"
PLUGIN_DURATION: Final = "urm.worker.plugin.duration"
_INSTRUMENTATION_NAME: Final = "urm_worker"
_METRICS_PATH: Final = "/v1/metrics"

Outcome = Literal["ok", "error"]

_provider: MeterProvider | None = None
_runtime: Runtime | None = None

_meter = otel_metrics.get_meter(_INSTRUMENTATION_NAME)
_activity_duration = _meter.create_histogram(
    ACTIVITY_DURATION,
    unit="s",
    description="Длительность одной activity",
    explicit_bucket_boundaries_advisory=DURATION_BUCKETS,
)
_plugin_duration = _meter.create_histogram(
    PLUGIN_DURATION,
    unit="s",
    description="Длительность одного действия плагина",
    explicit_bucket_boundaries_advisory=DURATION_BUCKETS,
)


def metrics_endpoint(environ: Mapping[str, str]) -> str | None:
    """Полный OTLP-эндпоинт метрик или ``None`` — экспорт выключен.

    ``OTEL_EXPORTER_OTLP_METRICS_ENDPOINT`` — полный адрес сигнала и берётся
    как есть; к общему ``OTEL_EXPORTER_OTLP_ENDPOINT`` добавляется
    ``/v1/metrics``, как у трасс.
    """
    specific = environ.get(METRICS_ENDPOINT_ENV, "").strip()
    if specific:
        return specific
    generic = environ.get(ENDPOINT_ENV, "").strip().rstrip("/")
    return f"{generic}{_METRICS_PATH}" if generic else None


def _service_version() -> str:
    try:
        return version("urm-worker")
    except PackageNotFoundError:
        return "unknown"


def _resource(env: Mapping[str, str]) -> Resource:
    return Resource.create(
        {
            "service.name": SERVICE_NAME,
            "service.version": _service_version(),
            "deployment.environment": env.get(ENVIRONMENT_ENV, "").strip() or "unknown",
        }
    )


def build_metric_reader(endpoint: str) -> PeriodicExportingMetricReader:
    """OTLP/HTTP-читатель на готовый сигнальный адрес."""
    return PeriodicExportingMetricReader(
        OTLPMetricExporter(endpoint=endpoint),
        export_interval_millis=EXPORT_INTERVAL_SECONDS * 1000,
    )


def configure_metrics(
    environ: Mapping[str, str] | None = None,
    *,
    metric_reader: MetricReader | None = None,
) -> bool:
    """Установить провайдер метрик; ``True``, когда экспорт включён.

    Провайдер ставится только при заданном эндпоинте — без него инструменты
    остаются no-op и процесс ведёт себя как раньше. ``metric_reader``
    подменяет OTLP-экспортёр готовым читателем, чтобы тест увидел записанное
    в памяти; боевой запуск его не передаёт. Повторный вызов не заменяет уже
    установленный провайдер.
    """
    global _provider  # noqa: PLW0603 — единственный провайдер процесса
    env = os.environ if environ is None else environ
    if _provider is not None:
        return True
    readers: list[MetricReader] = []
    if metric_reader is not None:
        readers.append(metric_reader)
    else:
        endpoint = metrics_endpoint(env)
        if endpoint is None:
            return False
        readers.append(build_metric_reader(endpoint))
    provider = MeterProvider(metric_readers=readers, resource=_resource(env))
    otel_metrics.set_meter_provider(provider)
    _provider = provider
    return True


def shutdown_metrics() -> None:
    """Сбросить накопленное и остановить провайдер; без экспорта — ничего."""
    global _provider
    provider, _provider = _provider, None
    if provider is not None:
        provider.shutdown()


def record_activity_duration(activity_type: str, seconds: float, *, outcome: Outcome) -> None:
    """Записать длительность activity: имя типа из входа интерсептора."""
    _activity_duration.record(seconds, {"activity.type": activity_type, "outcome": outcome})


def record_plugin_duration(action: str, seconds: float, *, outcome: Outcome) -> None:
    """Записать длительность действия плагина по имени из манифеста."""
    _plugin_duration.record(seconds, {"plugin.action": action, "outcome": outcome})


def _activity_type(fn: Callable[..., Any]) -> str:
    """Имя типа activity, под которым её обслуживает воркер.

    Берётся объявленное ``@activity.defn(name=...)`` или имя функции; вход
    интерсептора несёт саму функцию, а не строку типа.
    """
    definition = activity._Definition.from_callable(fn)
    if definition is not None and definition.name is not None:
        return str(definition.name)
    return str(getattr(fn, "__name__", "unknown"))


class MetricsInterceptor(Interceptor):
    """Интерсептор воркера: длительность каждой activity и её исход.

    Встаёт в цепочку рядом с ``TracingInterceptor`` клиента, а не вместо неё:
    воркер дописывает свои интерсепторы после унаследованных от клиента.
    """

    def intercept_activity(self, next: ActivityInboundInterceptor) -> ActivityInboundInterceptor:
        return _ActivityMetricsInterceptor(next)


class _ActivityMetricsInterceptor(ActivityInboundInterceptor):
    async def execute_activity(self, input: ExecuteActivityInput) -> object:
        activity_type = _activity_type(input.fn)
        started = time.perf_counter()
        outcome: Outcome = "ok"
        try:
            return await super().execute_activity(input)
        except BaseException:
            outcome = "error"
            raise
        finally:
            record_activity_duration(activity_type, time.perf_counter() - started, outcome=outcome)


def temporal_metrics_config(environ: Mapping[str, str] | None = None) -> TelemetryConfig | None:
    """Телеметрия core runtime Temporal или ``None`` без эндпоинта.

    Метрики SDK идут тем же OTLP/HTTP-приёмником: HTTP-протокол, cumulative-
    агрегация, длительности в секундах и общий префикс ``temporal_`` — по этим
    именам уже написаны запросы дашборда.
    """
    env = os.environ if environ is None else environ
    endpoint = metrics_endpoint(env)
    if endpoint is None:
        return None
    return TelemetryConfig(
        global_tags={
            "service.name": SERVICE_NAME,
            "service.version": _service_version(),
            "deployment.environment": env.get(ENVIRONMENT_ENV, "").strip() or "unknown",
        },
        attach_service_name=False,
        metrics=OpenTelemetryConfig(
            url=endpoint,
            http=True,
            metric_temporality=OpenTelemetryMetricTemporality.CUMULATIVE,
            durations_as_seconds=True,
        ),
        metric_prefix=TEMPORAL_METRIC_PREFIX,
    )


def temporal_runtime(environ: Mapping[str, str] | None = None) -> Runtime | None:
    """Runtime с экспортом метрик SDK; один на процесс, ``None`` без эндпоинта.

    Runtime создаётся до первого клиента Temporal и передаётся в
    ``Client.connect(runtime=...)``; без эндпоинта возвращается ``None``, и
    клиент берёт обычный runtime SDK.
    """
    # Один runtime на процесс, как требует SDK.
    global _runtime  # noqa: PLW0603
    if _runtime is not None:
        return _runtime
    telemetry = temporal_metrics_config(environ)
    if telemetry is None:
        return None
    _runtime = Runtime(telemetry=telemetry)
    return _runtime
