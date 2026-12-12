"""OpenTelemetry: трассировка воркера, W3C-распространение контекста, спаны-помощники.

Экспорт включается только заданным OTLP-эндпоинтом (HTTP/protobuf). Без него
провайдер остаётся в процессе, но спаны не уходят наружу; W3C TraceContext +
Baggage установлены всегда, поэтому воркер продолжает входящий ``traceparent``,
пишет ``trace_id`` в логи и передаёт контекст в httpx-запросы к API и в Temporal.
"""

from __future__ import annotations

import logging
import math
import os
from collections.abc import Iterator, Mapping
from contextlib import contextmanager
from importlib.metadata import PackageNotFoundError, version
from typing import Final

from opentelemetry import context as otel_context
from opentelemetry import propagate, trace
from opentelemetry.baggage.propagation import W3CBaggagePropagator
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.instrumentation.httpx import HTTPXClientInstrumentor
from opentelemetry.propagators.composite import CompositePropagator
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor
from opentelemetry.sdk.trace.sampling import ParentBased, TraceIdRatioBased
from opentelemetry.trace import Span, Status, StatusCode
from opentelemetry.trace.propagation.tracecontext import TraceContextTextMapPropagator

_LOGGER = logging.getLogger(__name__)

SERVICE_NAME: Final = "urm-worker"
DEFAULT_SAMPLE_RATIO: Final = 0.10
TRACES_ENDPOINT_ENV: Final = "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"
ENDPOINT_ENV: Final = "OTEL_EXPORTER_OTLP_ENDPOINT"
ENVIRONMENT_ENV: Final = "URM_OTEL_ENVIRONMENT"
SAMPLE_RATIO_ENV: Final = "URM_OTEL_SAMPLE_RATIO"
_INSTRUMENTATION_NAME: Final = "urm_worker"

AttributeValue = str | bool | int | float
Attributes = Mapping[str, AttributeValue | None]

_provider: TracerProvider | None = None


def parse_sample_ratio(raw: str | None) -> float:
    """Доля выборки из ``URM_OTEL_SAMPLE_RATIO``: 0..1, иначе 0.10 и одно предупреждение."""
    if raw is None or not raw.strip():
        return DEFAULT_SAMPLE_RATIO
    try:
        ratio = float(raw)
    except ValueError:
        ratio = math.nan
    if not 0.0 <= ratio <= 1.0:  # NaN тоже не проходит сравнение
        _LOGGER.warning(
            "invalid %s, using the default sample ratio",
            SAMPLE_RATIO_ENV,
            extra={"default_sample_ratio": DEFAULT_SAMPLE_RATIO},
        )
        return DEFAULT_SAMPLE_RATIO
    return ratio


def traces_endpoint(environ: Mapping[str, str]) -> str | None:
    """Заданный OTLP-эндпоинт трасс или ``None`` — экспорт выключен."""
    for name in (TRACES_ENDPOINT_ENV, ENDPOINT_ENV):
        value = environ.get(name, "").strip()
        if value:
            return value
    return None


def _service_version() -> str:
    try:
        return version("urm-worker")
    except PackageNotFoundError:
        return "unknown"


def configure_telemetry(environ: Mapping[str, str] | None = None) -> bool:
    """Установить распространение контекста, провайдер и, при эндпоинте, экспорт.

    Провайдер ставится всегда: без экспортёра спаны не покидают процесс, но
    остаются валидными — ``trace_id`` попадает в логи, а httpx и Temporal
    передают контекст дальше. Возвращает ``True``, если экспорт включён.
    Повторный вызов не заменяет уже установленный провайдер.
    """
    global _provider  # noqa: PLW0603 — единственный провайдер процесса
    env = os.environ if environ is None else environ
    propagate.set_global_textmap(
        CompositePropagator([TraceContextTextMapPropagator(), W3CBaggagePropagator()])
    )
    if not HTTPXClientInstrumentor().is_instrumented_by_opentelemetry:
        HTTPXClientInstrumentor().instrument()
    if _provider is not None:
        return traces_endpoint(env) is not None
    resource = Resource.create(
        {
            "service.name": SERVICE_NAME,
            "service.version": _service_version(),
            "deployment.environment": env.get(ENVIRONMENT_ENV, "").strip() or "unknown",
        }
    )
    provider = TracerProvider(
        resource=resource,
        sampler=ParentBased(TraceIdRatioBased(parse_sample_ratio(env.get(SAMPLE_RATIO_ENV)))),
    )
    endpoint = traces_endpoint(env)
    if endpoint is not None:
        # Экспортёр сам читает стандартные OTEL_EXPORTER_OTLP_* переменные.
        provider.add_span_processor(BatchSpanProcessor(OTLPSpanExporter()))
    trace.set_tracer_provider(provider)
    _provider = provider
    return endpoint is not None


def shutdown_telemetry() -> None:
    """Сбросить очередь спанов и остановить провайдер; без экспорта — ничего."""
    global _provider
    HTTPXClientInstrumentor().uninstrument()
    provider, _provider = _provider, None
    if provider is not None:
        provider.shutdown()


def parent_context(traceparent: str | None) -> otel_context.Context | None:
    """Контекст из сохранённого W3C ``traceparent`` или ``None`` (корневой трейс)."""
    if traceparent is None or not traceparent.strip():
        return None
    return propagate.extract({"traceparent": traceparent.strip()})


def _set_attributes(span: Span, attributes: Attributes | None) -> None:
    for key, value in (attributes or {}).items():
        if value is not None:
            span.set_attribute(key, value)


@contextmanager
def span(
    name: str,
    attributes: Attributes | None = None,
    *,
    context: otel_context.Context | None = None,
) -> Iterator[Span]:
    """Текущий спан на время блока; исключение записывается и пробрасывается."""
    tracer = trace.get_tracer(_INSTRUMENTATION_NAME)
    with tracer.start_as_current_span(
        name, context=context, record_exception=False, set_status_on_exception=False
    ) as current:
        _set_attributes(current, attributes)
        try:
            yield current
        except BaseException as error:
            current.record_exception(error)
            current.set_status(Status(StatusCode.ERROR, type(error).__name__))
            raise
