"""Worker → API `/internal/*`: регистрация манифеста плагинов
(``POST /internal/plugins/manifest``) и запуск синхронизации каталога шаблонов
(``POST /internal/catalog/sync``), чтение секрета (``GET
/internal/secrets/{name}``), список источников (``GET /internal/sources``) и
приём среза каталога (``POST /internal/sync/people``) и среза ящиков
(``POST /internal/sync/mailboxes``) — зеркало
``apps/api/crates/urm-api/src/internal.rs``.

Не часть SDK плагина (``urm_worker.plugins``) — плагин-автору эта сторона
вызова не видна, это внутренний транспорт worker'а. В SDK уходит только
``secret_resolver()``: он даёт ``ActionContext`` его единственный источник
секретов.
"""

from __future__ import annotations

import inspect
import json as json_lib
import logging
import ssl
from collections.abc import AsyncIterator, Mapping, Sequence
from contextlib import asynccontextmanager
from dataclasses import dataclass
from http import HTTPStatus
from pathlib import Path
from time import perf_counter
from typing import TYPE_CHECKING, Annotated, Any, Literal, Self
from urllib.parse import quote
from uuid import UUID, uuid4

import httpx
from pydantic import BaseModel, ConfigDict, Field, SecretStr, TypeAdapter, model_validator
from temporalio import activity

from urm_worker.access_contract import (
    AccessActionResult,
    AccessAdmissionRefusal,
    AccountResolutionResult,
    ResolveAccountInputs,
    selector_matches,
)
from urm_worker.delivery_contracts import (
    DELIVERY_BATCH_SIZE,
    DELIVERY_LEASE_SECONDS,
    ClaimedDelivery,
    DeliveryAck,
    DeliveryClaim,
    DeliveryOutcome,
    DeliveryReason,
)
from urm_worker.grant_contract import (
    AcquiredGrantWrite,
    GrantNoticePreparationResult,
    GrantWriteClaim,
    PendingGrantWrite,
)
from urm_worker.logging import request_id_scope
from urm_worker.people_contract import (
    PendingPersonCreate,
    PersonCreateReport,
    PersonCreateState,
)
from urm_worker.person_offboarding_contract import (
    AccessClosureResult,
    OffboardingMailbox,
    PendingOffboarding,
)
from urm_worker.plugins.context import Secret, SecretRef, SecretResolver, secret_ref_name
from urm_worker.plugins.identity import is_content_digest
from urm_worker.plugins.resources import (
    ResourceErrorCode,
    ResourceObject,
    ResourceOperationIntent,
    ResourceOperationRequest,
    ResourceOperationResult,
    ResourcePage,
    ResourcePlan,
    ResourceProbeResult,
    ResourceProviderSpec,
    ResourceReadRequest,
    ResourceRef,
)
from urm_worker.run_contract import (
    CancelRequestedRun,
    DryRunResult,
    RunReport,
    RunStepsReport,
    StepLogBatch,
    ToolResultBatch,
)
from urm_worker.sync_contract import MailboxBatch, PendingSyncSource, SourceRecord
from urm_worker.template_contract import (
    ActionPin,
    JournalAttemptClose,
    JournalStepOpen,
    JournalStepOpened,
    TemplateRunRequest,
)
from urm_worker.template_schedule_contract import TemplateScheduleRecord

if TYPE_CHECKING:
    from urm_worker.plugins.actions import ActionSpec
    from urm_worker.plugins.capabilities import Provider
    from urm_worker.plugins.manifest import Manifest, PluginManifest

_logger = logging.getLogger(__name__)

_REQUEST_TIMEOUT_SECONDS = 30.0
_CLIENT_LIMITS = httpx.Limits(max_connections=64, max_keepalive_connections=16)
_SHARED_CLIENTS: dict[tuple[float, str | None], httpx.AsyncClient] = {}
_CLIENT_DEFAULTS: dict[str, object] = {
    "timeout_seconds": _REQUEST_TIMEOUT_SECONDS,
    "ca_file": None,
}


def configure_api_client(*, timeout_seconds: float, ca_file: Path | None) -> None:
    """Configure pooled internal API client defaults from ``WorkerConfig``."""
    _CLIENT_DEFAULTS["timeout_seconds"] = timeout_seconds
    _CLIENT_DEFAULTS["ca_file"] = str(ca_file) if ca_file is not None else None


def _shared_client(timeout_seconds: float, ca_file: str | None) -> httpx.AsyncClient:
    key = (timeout_seconds, ca_file)
    client = _SHARED_CLIENTS.get(key)
    if client is not None and not client.is_closed:
        return client
    verify: bool | ssl.SSLContext = (
        ssl.create_default_context(cafile=ca_file) if ca_file is not None else True
    )
    client = httpx.AsyncClient(
        timeout=timeout_seconds,
        limits=_CLIENT_LIMITS,
        verify=verify,
    )
    _SHARED_CLIENTS[key] = client
    return client


async def close_shared_clients() -> None:
    """Close pooled internal API clients cleanly on worker shutdown."""
    clients = list(_SHARED_CLIENTS.values())
    _SHARED_CLIENTS.clear()
    for client in clients:
        if not client.is_closed:
            await client.aclose()


@asynccontextmanager
async def _client_scope(
    transport: httpx.AsyncBaseTransport | None,
    *,
    timeout_seconds: float | None = None,
) -> AsyncIterator[httpx.AsyncClient]:
    default_timeout = _CLIENT_DEFAULTS["timeout_seconds"]
    assert isinstance(default_timeout, float)
    ca_file = _CLIENT_DEFAULTS["ca_file"]
    assert ca_file is None or isinstance(ca_file, str)
    timeout = timeout_seconds if timeout_seconds is not None else default_timeout
    if transport is not None:
        async with httpx.AsyncClient(transport=transport, timeout=timeout) as client:
            yield client
        return
    yield _shared_client(timeout, ca_file)


def path_segment(value: str) -> str:
    """Один идентификатор как ровно один сегмент пути.

    Кодирует reserved-символы (``/``, ``?``, ``#``, ``%``, пробел и прочие),
    чтобы значение с ними не распалось на несколько сегментов, не открыло
    query или fragment и не исказило уже собранный путь. Принимает только
    значение сегмента: литеральные сегменты пути задаёт вызывающий, готовый
    URL сюда не передаётся. Слэш внутри идентификатора (``dry-run/<uuid>``)
    поэтому доезжает до одного path-параметра API как ``%2F``."""
    return quote(value, safe="")


class InternalApiError(RuntimeError):
    """Вызов ``/internal/*`` не удался — сеть, таймаут или код ответа вне 2xx.
    Причина — в ``__cause__``, никогда в тексте сообщения: текст ответа API
    на неудачный запрос за секретом не должен попасть в исключение и дальше
    в лог."""


class AccessAdmissionRejectedError(Exception):
    """A server-proved refusal of this fresh submission, without an accepted command."""


class NotificationDeliveryError(InternalApiError):
    """Недоступный или некорректный транспорт очереди; без payload в ошибке."""


class NotificationClaimLostError(NotificationDeliveryError):
    """409: этот захват больше не принадлежит воркеру; повтор запрещён."""


class ManifestRegistrationError(InternalApiError):
    """``POST /internal/plugins/manifest`` не удался. Вызывающий
    (``runner.py::main``) обязан деградировать по этому исключению, а не
    пробрасывать его дальше и ронять процесс."""


class CatalogSyncError(InternalApiError):
    """``POST /internal/catalog/sync`` не удался. Вызывающий
    (``runner.py::main``) деградирует так же, как на регистрации манифеста:
    каталог публикует API (fail-closed), воркер только запускает
    синхронизацию, поэтому её сбой не мешает обслуживать очередь."""


class SourceSyncError(InternalApiError):
    """``GET /internal/sources`` или ``POST /internal/sync/people`` не удался."""


class SecretResolutionError(InternalApiError):
    """``GET /internal/secrets/{name}`` не удался (в том числе 404: ссылка на
    несуществующий секрет — ошибка конфигурации источника, а не пустое
    значение)."""


class SecretStoreError(InternalApiError):
    """Запись секретного выхода в журнал попытки не удалась."""


class StepSecretWrite(BaseModel):
    """Секрет остаётся внутри activity; модель не передаётся в Temporal."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    attempt: int = Field(strict=True, ge=1)
    name: str
    value: SecretStr = Field(repr=False)


class RunReportingError(InternalApiError):
    """``POST /internal/runs`` не удался. Воркфлоу ловит эту ошибку и
    продолжает прогон: отчёт — телеметрия, а не шаг синхронизации."""


class JournalOpenError(InternalApiError):
    """``POST /internal/runs/{id}/journal/open`` не удался. Обработчик ещё не
    вызван, поэтому activity вправе упасть и повториться: повтор откроет ту же
    попытку идемпотентно."""


class JournalCloseError(InternalApiError):
    """``POST /internal/journal/steps/{id}/attempts/{attempt}/close`` не удался.
    Исход попытки — телеметрия: activity не повторяет уже выполненный внешний
    side effect ради доставки закрытия, а фиксирует разрыв в логе."""


class StepLogDeliveryError(InternalApiError):
    """``POST /internal/journal/steps/{step_id}/logs`` не удался. Строки лога —
    телеметрия: activity повторяет пачку ограниченно, а затем продолжает шаг."""


class ToolResultDeliveryError(InternalApiError):
    """``POST /internal/journal/steps/{step_id}/tools`` не удался. Результаты
    инструментов — сбоку от действия: activity повторяет пачку ограниченно, а
    затем продолжает шаг, не выдавая потерю доставки за сбой действия."""


class ToolResultCleanupGoneError(InternalApiError):
    """``POST /internal/journal/steps/{step_id}/tools`` ответил 410: попытка
    очищена. Результат отброшен терминально — повтор его не воскрешает."""


class GrantLifecycleError(InternalApiError):
    """Grant preparation or membership ``/internal/grants`` request did not
    удался. Ошибка одного уведомления не отменяет остальную пачку — решение о
    этом принимает воркфлоу, а не транспорт."""


class RunCancelError(InternalApiError):
    """``GET /internal/runs/cancel-requested`` или ``POST
    /internal/runs/{id}/canceled`` не удался. Сбой одного запуска не отменяет
    остальные — решение о продолжении принимает воркфлоу."""


class TemplateRunError(InternalApiError):
    """``GET /internal/template-runs/pending`` или ``POST
    /internal/template-runs/{id}/started|finished`` не удался. Сбой одной
    заявки не останавливает разбор остальных — решение принимает activity."""


class PeopleCreateError(InternalApiError):
    """``GET /internal/people/pending-create`` или ``POST
    /internal/people/{id}/create-result`` не удался. Ошибка одной заявки не
    отменяет остальную пачку — решение о продолжении принимает activity."""


class OffboardingError(InternalApiError):
    """``GET /internal/offboarding/pending``, ``GET
    /internal/offboarding/{id}/access-closure|mailboxes`` или ``POST
    /internal/offboarding/{id}/started|result`` не удался.
    Сбой одной заявки не останавливает разбор остальных — решение
    принимает activity."""


class TemplateScheduleError(InternalApiError):
    """``GET /internal/template-schedules`` не удался или ``POST
    /internal/template-schedules/{id}/request`` отвергнут не терминально.
    Temporal повторяет такую ошибку."""


class ScheduledRunRefusedError(TemplateScheduleError):
    """``POST /internal/template-schedules/{id}/request`` ответил 404 или 409:
    расписание исчезло, выключено или у шаблона нет опубликованной версии.
    Терминально — activity логирует и не повторяет, Temporal её не ретраит."""


class RegistrationSummary(BaseModel):
    """Тело ответа API — сколько строк было записано, без содержимого схем."""

    providers: int
    actions: int


class ClaimedResourceRead(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    id: UUID
    lease_id: UUID
    source_id: UUID
    package: str
    resource_spec: ResourceProviderSpec
    kind: str
    config: dict[str, Any] = Field(repr=False)
    content_digest: str
    request: ResourceReadRequest = Field(discriminator="kind")


class ResourceReadClaims(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    items: list[ClaimedResourceRead] = Field(max_length=5)


class ClaimedResourceOperation(BaseModel):
    """Один арендованный запуск операции: API уже разрешил запрос и права.

    ``config`` — конфигурация источника со ссылками на секреты, поэтому без
    ``repr``. ``action`` — закрепление действия провайдера, которое обязано
    совпасть с установленным пакетом; ``resource_spec`` — та же замороженная
    схема, против которой публиковался план."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    state: Literal["execute"] = "execute"
    operation_id: UUID
    lease_id: UUID
    source_id: UUID
    kind: str
    config: dict[str, Any] = Field(repr=False)
    content_digest: str
    resource_spec: ResourceProviderSpec
    request: ResourceOperationRequest
    action: ActionPin


class CompletedResourceOperation(BaseModel):
    """Повтор операции, у которой уже записан итог: провайдер не вызывается."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    state: Literal["completed"] = "completed"
    result: ResourceOperationResult
    ref: ResourceRef


class ResourceOperationCompletionError(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    code: ResourceErrorCode


class ResourceOperationCompletion(BaseModel):
    """Authoritative persisted outcome returned by the operation owner."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    operation_id: UUID
    lease_id: UUID
    status: Literal["succeeded", "failed", "unknown"]
    result: ResourceOperationResult | None
    ref: ResourceRef | None
    error: ResourceOperationCompletionError | None

    @model_validator(mode="after")
    def coherent_outcome(self) -> Self:
        if self.status == "succeeded":
            if self.result is None or self.ref is None or self.error is not None:
                raise ValueError("invalid successful completion")
        elif self.result is not None or self.ref is not None or self.error is None:
            raise ValueError("invalid failed completion")
        elif (self.status == "unknown") != (self.error.code == "effect_unknown"):
            raise ValueError("invalid effect classification")
        return self


class PendingResourcePlan(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    state: Literal["pending"]
    operation_id: UUID


class ReadyResourcePlan(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    state: Literal["ready"]
    operation_id: UUID
    plan: ResourcePlan


class FailedResourcePlan(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    state: Literal["failed"]
    operation_id: UUID
    error: ResourceOperationCompletionError


ResourcePlanningResponse = Annotated[
    PendingResourcePlan | ReadyResourcePlan | FailedResourcePlan, Field(discriminator="state")
]
_RESOURCE_PLANNING_RESPONSE: TypeAdapter[ResourcePlanningResponse] = TypeAdapter(
    ResourcePlanningResponse
)


ResourceOperationClaim = Annotated[
    ClaimedResourceOperation | CompletedResourceOperation, Field(discriminator="state")
]

_RESOURCE_OPERATION_CLAIM: TypeAdapter[ResourceOperationClaim] = TypeAdapter(ResourceOperationClaim)


class CatalogSyncItem(BaseModel):
    """Исход синхронизации текущего шаблона; у отказа revision равна null."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    name: str
    status: Literal["created", "updated", "unchanged", "rejected"]
    revision: int | None = Field(strict=True, ge=1, le=2**63 - 1)
    error: str | None = None


class CatalogSyncSummary(BaseModel):
    """Тело ответа ``POST /internal/catalog/sync`` — по записи на шаблон."""

    items: list[CatalogSyncItem]


def _provider_payload(provider: type[Provider]) -> dict[str, Any]:
    return {
        "kind": provider.kind,
        "config_schema": provider.config_schema.model_json_schema(),
        "resources": provider.resources.model_dump(mode="json") if provider.resources else None,
    }


def _action_payload(spec: ActionSpec) -> dict[str, Any]:
    return {
        "name": spec.name,
        "description": inspect.getdoc(spec.handler),
        "inputs_schema": spec.inputs.model_json_schema(),
        "outputs_schema": spec.outputs.model_json_schema(),
        "undo": spec.undo,
        "example_output": spec.example_output,
        "form_check": spec.form_check,
    }


def _manifest_payload(manifest: Manifest) -> dict[str, Any]:
    """Тело запроса — ``internal.rs::RegisterManifestInput``'а зеркало поле в
    поле. Только JSON-схемы (``model_json_schema()``), никогда значения:
    структурно неоткуда взяться разрешённому секрету — ``Provider``/``ActionSpec``
    несут классы и pydantic-модели, не вызванные экземпляры с секретами внутри."""
    return {
        "plugins": [
            {
                "package": plugin.package,
                "content_digest": _digest_payload(plugin),
                "distribution_version": plugin.distribution_version,
                "providers": [_provider_payload(provider) for provider in plugin.providers],
                "actions": [_action_payload(spec) for spec in plugin.actions],
            }
            for plugin in manifest.plugins
        ],
    }


def _digest_payload(plugin: PluginManifest) -> str:
    """``content_digest`` плагина — обязательная строка ``sha256:<64 lowerhex>``.

    Никогда ``None``/пустая/верхний регистр: отсутствие замороженной
    идентичности — баг боевого пути, а не «поле без значения», и вызов
    регистрации обязан упасть до сети, а не послать API нулевой дайджест."""
    digest = plugin.content_digest
    if not is_content_digest(digest):
        message = (
            f"плагин {plugin.package!r}: content_digest обязателен и должен быть "
            "sha256:<64 строчных hex-цифр>"
        )
        raise ValueError(message)
    return digest


@dataclass(frozen=True)
class _Endpoint:
    """Адрес API, bearer-токен и транспорт — общее для всех вызовов ниже.
    ``transport`` — точка внедрения тестового ``httpx.MockTransport`` вместо
    настоящей сети; ``None`` — обычный сетевой транспорт."""

    api_url: str
    internal_token: str
    transport: httpx.AsyncBaseTransport | None = None

    async def request(
        self,
        method: str,
        path: str,
        *,
        json: dict[str, Any] | None = None,
    ) -> httpx.Response:
        """Один запрос к ``/internal/*``; ``httpx.HTTPError`` — наверх,
        вызывающий переводит её в свой класс ``InternalApiError``.

        ``request_id`` у каждого вызова свой: он уходит в API заголовком
        ``x-request-id``, поэтому обе стороны пишут один и тот же id в лог, а
        собственные записи воркера внутри вызова несут его же."""
        url = f"{self.api_url.rstrip('/')}{path}"
        request_id = str(uuid4())
        with request_id_scope(request_id):
            started = perf_counter()
            client_ready: float | None = None
            status_code: int | None = None
            try:
                async with _client_scope(self.transport) as client:
                    client_ready = perf_counter()
                    response = await client.request(
                        method,
                        url,
                        json=json,
                        headers={
                            "Authorization": f"Bearer {self.internal_token}",
                            "x-request-id": request_id,
                        },
                    )
                    status_code = response.status_code
                    response.raise_for_status()
                    return response
            finally:
                # Only timings, status and the server-issued run UUID. Never include
                # URL, payload, authorization, exception text or resolved secrets.
                logging.getLogger(__name__).info(
                    "internal API request duration",
                    extra={
                        "duration_ms": (perf_counter() - started) * 1000,
                        "client_setup_ms": (client_ready - started) * 1000
                        if client_ready is not None
                        else None,
                        "status_code": status_code,
                        "temporal_run_id": activity.info().workflow_run_id
                        if activity.in_activity()
                        else None,
                    },
                )


@dataclass(frozen=True)
class AccessActionEndpoint:
    """Activity-bound provenance; plugins cannot supply actor or source configuration."""

    temporal_run_id: str
    step_id: str
    attempt: int
    pin: ActionPin
    api_url: str
    internal_token: str
    transport: httpx.AsyncBaseTransport | None = None

    def __post_init__(self) -> None:
        UUID(self.step_id)
        if type(self.attempt) is not int or self.attempt < 1 or not self.temporal_run_id:
            raise ValueError("access command requires a run and an actual positive attempt")
        if self.pin.name not in {"access.grant", "access.adopt", "access.renew", "access.revoke"}:
            raise ValueError("access command requires an access pin")
        if self.pin.undo is not None:
            raise ValueError("access command cannot have automatic undo")

    @property
    def path(self) -> str:
        return f"/internal/runs/{path_segment(self.temporal_run_id)}/access-actions"

    async def submit(self, inputs: Mapping[str, Any]) -> AccessActionResult:
        endpoint = _Endpoint(self.api_url, self.internal_token, self.transport)
        try:
            response = await endpoint.request(
                "POST",
                self.path,
                json={
                    "step_id": self.step_id,
                    "attempt": self.attempt,
                    "pin": self.pin.model_dump(mode="json"),
                    "inputs": dict(inputs),
                },
            )
            result = AccessActionResult.model_validate(response.json())
            if result.action != self.pin.name:
                raise ValueError("access receipt action mismatch")
            return result
        except httpx.HTTPStatusError as error:
            if error.response.status_code == HTTPStatus.CONFLICT:
                try:
                    refusal = AccessAdmissionRefusal.model_validate(error.response.json())
                    if (
                        refusal.temporal_run_id == self.temporal_run_id
                        and refusal.step_id == UUID(self.step_id)
                        and refusal.attempt == self.attempt
                        and refusal.action == self.pin.name
                    ):
                        raise AccessAdmissionRejectedError from None
                except ValueError:
                    pass
            raise InternalApiError("access command submission failed") from None
        except (httpx.HTTPError, ValueError):
            raise InternalApiError("access command submission failed") from None

    async def read(self, command_id: str) -> AccessActionResult:
        endpoint = _Endpoint(self.api_url, self.internal_token, self.transport)
        try:
            response = await endpoint.request(
                "GET",
                f"{self.path}/{path_segment(command_id)}"
                f"?step_id={path_segment(self.step_id)}&attempt={self.attempt}",
            )
            result = AccessActionResult.model_validate(response.json())
            if str(result.command_id) != command_id or result.action != self.pin.name:
                raise ValueError("access receipt identity mismatch")
            return result
        except (httpx.HTTPError, ValueError):
            raise InternalApiError("access command receipt read failed") from None


@dataclass(frozen=True)
class AccessAccountResolutionEndpoint:
    """Read-only resolution preflight bound to the immutable action journal proof."""

    temporal_run_id: str
    step_id: str
    attempt: int
    pin: ActionPin
    api_url: str
    internal_token: str
    transport: httpx.AsyncBaseTransport | None = None

    def __post_init__(self) -> None:
        UUID(self.step_id)
        if type(self.attempt) is not int or self.attempt < 1 or not self.temporal_run_id:
            raise ValueError("account resolution requires a run and an actual positive attempt")
        if self.pin.name != "access.resolve_account" or self.pin.undo is not None:
            raise ValueError("account resolution requires its pinned action without undo")

    async def resolve(self, inputs: Mapping[str, Any]) -> AccountResolutionResult:
        endpoint = _Endpoint(self.api_url, self.internal_token, self.transport)
        try:
            validated = ResolveAccountInputs.model_validate(inputs)
            response = await endpoint.request(
                "POST",
                f"/internal/runs/{path_segment(self.temporal_run_id)}/access-account-resolution",
                json={
                    "step_id": self.step_id,
                    "attempt": self.attempt,
                    "pin": self.pin.model_dump(mode="json"),
                    "inputs": validated.model_dump(mode="json"),
                },
            )
            result = AccountResolutionResult.model_validate(response.json())
            if result.source_id != validated.selector.source_id:
                raise ValueError("account resolution source mismatch")
            if result.account is not None and not selector_matches(validated.selector, result):
                raise ValueError("account resolution does not match the selector")
            return result
        except (httpx.HTTPError, ValueError):
            raise InternalApiError("account resolution preflight failed") from None


@dataclass(frozen=True)
class ResourceReadEndpoint:
    api_url: str
    internal_token: str
    transport: httpx.AsyncBaseTransport | None = None

    async def claim(self) -> list[ClaimedResourceRead]:
        try:
            response = await _Endpoint(self.api_url, self.internal_token, self.transport).request(
                "POST",
                "/internal/resource-reads/claim",
            )
            return ResourceReadClaims.model_validate(response.json()).items
        except (httpx.HTTPError, ValueError):
            raise InternalApiError("resource read claim failed") from None

    async def complete(
        self,
        claim: ClaimedResourceRead,
        *,
        result: ResourcePage | ResourceObject | ResourceProbeResult | None,
        error: ResourceErrorCode | None,
    ) -> None:
        if (result is None) == (error is None):
            raise ValueError("resource read completion requires exactly one outcome")
        try:
            await _Endpoint(self.api_url, self.internal_token, self.transport).request(
                "POST",
                f"/internal/resource-reads/{claim.id}/complete",
                json={
                    "lease_id": str(claim.lease_id),
                    "result": result.model_dump(mode="json") if result is not None else None,
                    "error": {"code": error} if error is not None else None,
                },
            )
        except httpx.HTTPError:
            raise InternalApiError("resource read completion failed") from None


@dataclass(frozen=True)
class ResourcePlanningEndpoint:
    """Planning request bound to the actual activity journal identity."""

    temporal_run_id: str
    step_id: str
    attempt: int
    pin: ActionPin
    api_url: str
    internal_token: str
    transport: httpx.AsyncBaseTransport | None = None

    def __post_init__(self) -> None:
        UUID(self.step_id)
        if type(self.attempt) is not int or self.attempt < 1 or not self.temporal_run_id:
            raise ValueError("resource planning requires a run and an actual positive attempt")
        if self.pin.name != "resource.plan" or self.pin.undo is not None:
            raise ValueError("resource planning requires its pinned action without undo")

    async def plan(self, intent: ResourceOperationIntent) -> ResourcePlanningResponse:
        try:
            response = await _Endpoint(self.api_url, self.internal_token, self.transport).request(
                "POST",
                f"/internal/runs/{path_segment(self.temporal_run_id)}/resource-operations/plan",
                json={
                    "step_id": self.step_id,
                    "attempt": self.attempt,
                    "pin": self.pin.model_dump(mode="json"),
                    "intent": intent.model_dump(mode="json"),
                },
            )
            return _RESOURCE_PLANNING_RESPONSE.validate_python(response.json())
        except (httpx.HTTPError, ValueError):
            raise InternalApiError("resource planning request failed") from None


@dataclass(frozen=True)
class ResourceOperationEndpoint:
    """Провенанс одной управляемой мутации: прогон, шаг, попытка и закрепление.

    Плагин не задаёт ни аренду, ни автора, ни запрос: он называет только
    ``operation_id``, а аренду, права и повтор выдаёт API. Пин — закрепление
    обёртки ``resource.execute`` (не действия провайдера): API сверяет его со
    своим и возвращает закрепление действия провайдера в claim'е."""

    temporal_run_id: str
    step_id: str
    attempt: int
    pin: ActionPin
    api_url: str
    internal_token: str
    transport: httpx.AsyncBaseTransport | None = None

    def __post_init__(self) -> None:
        UUID(self.step_id)
        if type(self.attempt) is not int or self.attempt < 1 or not self.temporal_run_id:
            raise ValueError("resource operation requires a run and an actual positive attempt")
        if self.pin.undo is not None:
            raise ValueError("resource operation cannot have automatic undo")

    @property
    def path(self) -> str:
        return f"/internal/runs/{path_segment(self.temporal_run_id)}/resource-operations/claim"

    async def claim(self, operation_id: UUID) -> ResourceOperationClaim:
        try:
            response = await _Endpoint(self.api_url, self.internal_token, self.transport).request(
                "POST",
                self.path,
                json={
                    "operation_id": str(operation_id),
                    "step_id": self.step_id,
                    "attempt": self.attempt,
                    "pin": self.pin.model_dump(mode="json"),
                },
            )
            claim = _RESOURCE_OPERATION_CLAIM.validate_python(response.json())
        except (httpx.HTTPError, ValueError):
            raise InternalApiError("resource operation claim failed") from None
        if isinstance(claim, ClaimedResourceOperation) and claim.operation_id != operation_id:
            raise InternalApiError("resource operation claim identity mismatch")
        return claim

    def scoped_secret_resolver(self, claim: ClaimedResourceOperation) -> SecretResolver:
        """Resolve every reference through the operation/lease owner, with no fallback."""

        async def resolve(ref: SecretRef) -> Secret:
            name = secret_ref_name(str(ref))
            if not name:
                raise SecretResolutionError("resource secret resolution failed")
            try:
                response = await _Endpoint(
                    self.api_url, self.internal_token, self.transport
                ).request(
                    "POST",
                    f"/internal/runs/{path_segment(self.temporal_run_id)}/resource-operations/{claim.operation_id}/secret",
                    json={"lease_id": str(claim.lease_id), "name": name},
                )
                body = response.json()
                if (
                    not isinstance(body, dict)
                    or body.get("name") != name
                    or not isinstance(body.get("value"), str)
                ):
                    raise ValueError("invalid secret response")
                return Secret(body["value"])
            except (httpx.HTTPError, ValueError, KeyError):
                raise SecretResolutionError("resource secret resolution failed") from None

        return resolve

    async def complete(
        self,
        operation_id: UUID,
        *,
        lease_id: UUID,
        result: ResourceOperationResult | None,
        error: ResourceErrorCode | None,
    ) -> ResourceOperationCompletion:
        if (result is None) == (error is None):
            raise ValueError("resource operation completion requires exactly one outcome")
        try:
            response = await _Endpoint(self.api_url, self.internal_token, self.transport).request(
                "POST",
                f"/internal/resource-operations/{operation_id}/complete",
                json={
                    "lease_id": str(lease_id),
                    "result": result.model_dump(mode="json") if result is not None else None,
                    "error": {"code": error} if error is not None else None,
                },
            )
            completion = ResourceOperationCompletion.model_validate(response.json())
            if completion.operation_id != operation_id or completion.lease_id != lease_id:
                raise ValueError("completion identity mismatch")
            return completion
        except (httpx.HTTPError, ValueError):
            raise InternalApiError("resource operation completion failed") from None


async def register_manifest(
    manifest: Manifest,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> RegistrationSummary:
    """``POST /internal/plugins/manifest`` — полный снимок установленных
    плагинов. API атомарно обновляет имеющиеся строки и удаляет отсутствующие;
    повторный вызов с тем же снимком при рестарте идемпотентен. При разных
    версиях воркеров последний успешный вызов побеждает, не выбирая образ.

    Никогда не логирует тело запроса или ответа — только его размер в
    сущностях (``_logger.debug`` ниже) — тот же принцип, что у
    ``internal.rs::register_plugin_manifest``'а собственной лог-строки.

    ``transport`` — точка внедрения тестового ``httpx.MockTransport`` вместо
    настоящей сети; ``None`` (по умолчанию) — обычный сетевой транспорт.

    # Raises

    [`ManifestRegistrationError`][] при сетевой ошибке, таймауте или ответе
    вне 2xx. Не перехватывает исключения из построения ``payload`` (например,
    ошибку сериализации схемы) — это баг плагина/SDK, не деградируемый сбой
    внешнего сервиса, и должен быть виден вызывающему как есть.
    """
    payload = _manifest_payload(manifest)
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("POST", "/internal/plugins/manifest", json=payload)
    except httpx.HTTPError as error:
        message = f"failed to register the plugin manifest at {api_url}"
        raise ManifestRegistrationError(message) from error

    summary = RegistrationSummary.model_validate(response.json())
    _logger.debug(
        "registered plugin manifest: %d plugin(s), %d provider(s), %d action(s)",
        len(manifest.plugins),
        summary.providers,
        summary.actions,
    )
    return summary


async def sync_catalog(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> CatalogSyncSummary:
    """``POST /internal/catalog/sync`` — запустить синхронизацию каталога
    шаблонов из ``templates/`` после регистрации манифеста.

    API публикует каталог fail-closed: шаблон без версии, с неизвестным
    действием или неисполнимым графом отвергается и приезжает записью
    ``rejected``, а не пропадает молча. Воркер — только триггер: тела запроса
    нет, решение о публикации принимает API, поэтому повторный вызов безопасен.

    Никогда не логирует тело ответа — ни имена, ни ошибки записей: сводку по
    статусам и имена отвергнутых шаблонов печатает вызывающий
    (``runner._sync_catalog``), а тела документов в лог не попадают.

    ``transport`` — точка внедрения тестового ``httpx.MockTransport`` вместо
    настоящей сети; ``None`` (по умолчанию) — обычный сетевой транспорт.

    # Raises

    [`CatalogSyncError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("POST", "/internal/catalog/sync")
    except httpx.HTTPError as error:
        message = f"failed to sync the template catalog at {api_url}"
        raise CatalogSyncError(message) from error

    # A 2xx with a body this client cannot parse is the same degradation as a
    # network failure: the worker only triggers the sync, so it must not crash
    # its start over a response shape it did not expect. `response.json()`
    # raises `json.JSONDecodeError` and `model_validate` raises
    # `pydantic.ValidationError`; both are `ValueError`.
    try:
        summary = CatalogSyncSummary.model_validate(response.json())
    except ValueError as error:
        message = f"the template catalog sync response at {api_url} was not a catalog report"
        raise CatalogSyncError(message) from error
    _logger.debug("synced the template catalog: %d item(s)", len(summary.items))
    return summary


async def fetch_secret(
    name: str,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> Secret:
    """``GET /internal/secrets/{name}`` — расшифрованное значение как
    ``Secret``. Логируется только имя, никогда значение — симметрично
    ``internal.rs::get_secret``.

    # Raises

    [`SecretResolutionError`][] при сетевой ошибке, таймауте или ответе вне
    2xx (404 — ссылка на несуществующий секрет).
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("GET", f"/internal/secrets/{path_segment(name)}")
    except httpx.HTTPError as error:
        message = f"failed to resolve secret {name!r}"
        raise SecretResolutionError(message) from error
    _logger.debug("resolved secret %s", name)
    return Secret(str(response.json()["value"]))


async def store_step_secret(
    step_id: str,
    write: StepSecretWrite,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """Сохранить секретный выход с владельцем шага и попытки.

    # Raises

    [`SecretStoreError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    path = f"/internal/journal/steps/{path_segment(step_id)}/secrets"
    try:
        await endpoint.request(
            "POST",
            path,
            json={
                "attempt": write.attempt,
                "name": write.name,
                "value": write.value.get_secret_value(),
            },
        )
    except httpx.HTTPError:
        # HTTP exceptions retain the request body; never send that chain to Temporal.
        message = f"failed to store secret for step {step_id!r} attempt {write.attempt}"
        raise SecretStoreError(message) from None
    _logger.debug("stored secret %s for step %s attempt %d", write.name, step_id, write.attempt)


async def claim_notification_deliveries(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> DeliveryClaim:
    """Один ограниченный захват; адреса и токены остаются у activity."""
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request(
            "POST",
            "/internal/notification-deliveries/claim",
            json={"batch": DELIVERY_BATCH_SIZE, "lease_seconds": DELIVERY_LEASE_SECONDS},
        )
        return DeliveryClaim.model_validate(response.json())
    except (httpx.HTTPError, ValueError):
        # ValidationError может цитировать весь payload, поэтому цепочку не передаём.
        raise NotificationDeliveryError("notification claim unavailable") from None


async def ack_notification_delivery(  # noqa: PLR0913 — зеркало CAS ack и общего транспорта
    delivery: ClaimedDelivery,
    *,
    outcome: DeliveryOutcome,
    accepted_recipients: Sequence[str],
    reason: DeliveryReason | None = None,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> DeliveryAck:
    """Один CAS ack. 409 терминален; сеть не повторяет SMTP или ack."""
    accepted = list(accepted_recipients)
    if (outcome == "sent" and accepted != [delivery.mail_to]) or (outcome != "sent" and accepted):
        raise NotificationDeliveryError("notification acceptance proof invalid")
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request(
            "POST",
            f"/internal/notification-deliveries/{delivery.id}/ack",
            json={
                "token": str(delivery.claim_token),
                "outcome": outcome,
                "reason": reason,
                "accepted_recipients": accepted,
            },
        )
        return DeliveryAck.model_validate(response.json())
    except httpx.HTTPStatusError as error:
        if error.response.status_code == HTTPStatus.CONFLICT:
            raise NotificationClaimLostError("notification claim lost") from None
        raise NotificationDeliveryError("notification ack unavailable") from None
    except (httpx.HTTPError, ValueError):
        raise NotificationDeliveryError("notification ack unavailable") from None


async def list_sources(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> list[SourceRecord]:
    """``GET /internal/sources`` — все источники с конфигурацией (ссылки на
    секреты, не значения).

    # Raises

    [`SourceSyncError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("GET", "/internal/sources")
    except httpx.HTTPError as error:
        message = "failed to list sources"
        raise SourceSyncError(message) from error
    sources = [SourceRecord.model_validate(item) for item in response.json()]
    _logger.debug("listed %d source(s)", len(sources))
    return sources


async def list_pending_sync_sources(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> list[PendingSyncSource]:
    """``GET /internal/sources/pending-sync`` — источники с непогашенной
    заявкой «синхронизировать сейчас».

    # Raises

    [`SourceSyncError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("GET", "/internal/sources/pending-sync")
    except httpx.HTTPError as error:
        message = "failed to list sources pending a sync request"
        raise SourceSyncError(message) from error
    pending = [PendingSyncSource.model_validate(item) for item in response.json()]
    _logger.debug("listed %d source(s) pending a sync request", len(pending))
    return pending


async def mark_sync_started(
    source_id: str,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/sources/{id}/sync-started`` — погасить заявку после
    запуска расписания. Идемпотентно на стороне API.

    # Raises

    [`SourceSyncError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        await endpoint.request("POST", f"/internal/sources/{path_segment(source_id)}/sync-started")
    except httpx.HTTPError as error:
        message = f"failed to clear the sync request of source {source_id!r}"
        raise SourceSyncError(message) from error
    _logger.debug("cleared the sync request of source %s", source_id)


async def sync_people(
    batch: dict[str, Any],
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> dict[str, int]:
    """``POST /internal/sync/people`` — идемпотентный upsert среза каталога
    (``docs/ru/architecture.md``). Логируются только счётчики ответа, никогда
    сам батч: он несёт атрибуты людей.

    # Raises

    [`SourceSyncError`][] при сетевой ошибке, таймауте или ответе вне 2xx
    (400 — например, членство со ссылкой, которая не резолвится).
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("POST", "/internal/sync/people", json=batch)
    except httpx.HTTPError as error:
        message = "failed to sync the directory snapshot"
        raise SourceSyncError(message) from error
    summary = {key: int(value) for key, value in response.json().items()}
    _logger.info(
        "synced a directory snapshot: %d account(s), %d group(s), %d membership(s)",
        summary.get("accounts", 0),
        summary.get("groups", 0),
        summary.get("memberships", 0),
    )
    return summary


async def sync_mailboxes(
    batch: Mapping[str, Any] | MailboxBatch,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> int:
    """``POST /internal/sync/mailboxes`` — идемпотентный upsert среза ящиков
    (``migrations/0017_mailbox.sql``). Логируется только счётчик ответа, никогда
    сам батч: он несёт адреса ящиков.

    # Raises

    [`SourceSyncError`][] при сетевой ошибке, таймауте или ответе вне 2xx
    (400 — ``source_id`` не UUID, отвергнутый батч). Неизвестный источник API
    отвергает так же, как ``sync_people``.
    """
    payload = batch.model_dump() if isinstance(batch, MailboxBatch) else dict(batch)
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("POST", "/internal/sync/mailboxes", json=payload)
    except httpx.HTTPError as error:
        message = "failed to sync the mailbox snapshot"
        raise SourceSyncError(message) from error
    count = int(response.json()["mailboxes"])
    _logger.info("synced a mailbox snapshot: %d mailbox(es)", count)
    return count


async def prepare_grant_notices(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> GrantNoticePreparationResult:
    """API owns bounded stage selection, recipient resolution and rendering."""
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("POST", "/internal/grants/notices/prepare", json={})
        return GrantNoticePreparationResult.model_validate(response.json())
    except (httpx.HTTPError, ValueError):
        # Never expose API response text or validation inputs in Temporal failures.
        raise GrantLifecycleError("failed to prepare grant notices") from None


async def list_pending_grants_for_apply(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> list[PendingGrantWrite]:
    """``GET /internal/grants/pending-apply`` — доступы, которым API уже
    записал намерение выдать членство и ждёт внешней записи. Порядок задаёт
    API (``granted_at, id``), воркфлоу его не переупорядочивает. Логируется
    только количество, никогда DN или имена.

    # Raises

    [`GrantLifecycleError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("GET", "/internal/grants/pending-apply")
    except httpx.HTTPError as error:
        message = "failed to list grants pending an apply"
        raise GrantLifecycleError(message) from error
    grants = [PendingGrantWrite.model_validate(item) for item in response.json()]
    _logger.info("listed %d grant(s) pending an apply", len(grants))
    return grants


async def claim_grant_write(  # noqa: PLR0913 — сигнатуру задаёт контракт claim
    grant_id: str,
    *,
    operation_id: str,
    kind: Literal["apply", "remove"],
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> AcquiredGrantWrite | None:
    """Получить свежую запись только при одноразовом разрешении на эффект.

    Сбой или неопределённый ответ прерывает activity до действия. Claim не
    истекает и не освобождается: повтор activity не повторяет внешний эффект.
    Списки pending дают только кандидатов, не разрешение писать в каталог.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request(
            "POST",
            f"/internal/grants/{path_segment(grant_id)}/write-claim",
            json={"operation_id": operation_id, "kind": kind},
        )
    except httpx.HTTPError as cause:
        message = "failed to claim a directory write for a grant"
        raise GrantLifecycleError(message) from cause
    claim = GrantWriteClaim.model_validate(response.json())
    if not claim.claimed or claim.record is None:
        return None
    if claim.record.grant_id != grant_id:
        message = "directory write claim returned a different grant"
        raise GrantLifecycleError(message)
    return claim.record


async def report_grant_apply(  # noqa: PLR0913 — сигнатуру задаёт контракт отчёта
    grant_id: str,
    *,
    operation_id: str,
    ok: bool,
    owned: bool,
    error: str | None,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/grants/{id}/apply-result`` — сообщить исход записи
    членства. ``owned`` несёт доказательство владения: ``True`` только когда
    действие каталога сообщило реальное изменение, то есть URM создал участие.
    Уже существующее участие (``changed == 0``) отчитывается ``owned=False``,
    чтобы API не назвало его своим и отзыв его не удалил. ``operation_id``
    связывает отчёт с приобретённым claim. Только подтверждённый успех закрывает
    операцию; сбой оставляет claim для расследования, не для повтора эффекта.
    Логируется только идентификатор и флаги,
    никогда текст ошибки: он может цитировать чужую систему.

    # Raises

    [`GrantLifecycleError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        await endpoint.request(
            "POST",
            f"/internal/grants/{path_segment(grant_id)}/apply-result",
            json={"operation_id": operation_id, "ok": ok, "error": error, "owned": owned},
        )
    except httpx.HTTPError as cause:
        message = "failed to record the apply result for a grant"
        raise GrantLifecycleError(message) from cause
    _logger.debug("recorded the apply result of grant %s: ok=%s owned=%s", grant_id, ok, owned)


async def list_pending_grants_for_remove(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> list[PendingGrantWrite]:
    """``GET /internal/grants/pending-remove`` — отозванные доступы, членство
    которых надо снять. Тот же порядок и та же форма, что у
    :func:`list_pending_grants_for_apply`. Логируется только количество.

    # Raises

    [`GrantLifecycleError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("GET", "/internal/grants/pending-remove")
    except httpx.HTTPError as error:
        message = "failed to list grants pending a removal"
        raise GrantLifecycleError(message) from error
    grants = [PendingGrantWrite.model_validate(item) for item in response.json()]
    _logger.info("listed %d grant(s) pending a removal", len(grants))
    return grants


async def report_grant_removed(  # noqa: PLR0913 — сигнатуру задаёт контракт отчёта
    grant_id: str,
    *,
    operation_id: str,
    ok: bool,
    error: str | None,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/grants/{id}/remove-result`` — сообщить исход снятия
    членства для приобретённого ``operation_id``. Сбой оставляет claim для
    расследования; повтор activity не выполняет снятие снова. Логируется только
    идентификатор и флаг, никогда текст ошибки.

    # Raises

    [`GrantLifecycleError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        await endpoint.request(
            "POST",
            f"/internal/grants/{path_segment(grant_id)}/remove-result",
            json={"operation_id": operation_id, "ok": ok, "error": error},
        )
    except httpx.HTTPError as cause:
        message = "failed to record the removal result for a grant"
        raise GrantLifecycleError(message) from cause
    _logger.debug("recorded the removal result of grant %s: ok=%s", grant_id, ok)


async def revoke_expired_grant(
    grant_id: str,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/grants/{id}/revoke-expired`` — отметить истёкший
    доступ отозванным.

    Вызов не идемпотентен: доступ, уже закрытый к моменту вызова (например,
    отозванный оператором между листингом и вызовом), API отвечает вне 2xx
    (404), и вызывающий считает это сбойным отзывом доступа, а не молчаливым
    успехом.

    # Raises

    [`GrantLifecycleError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        await endpoint.request(
            "POST", f"/internal/grants/{path_segment(grant_id)}/revoke-expired", json={}
        )
    except httpx.HTTPError as error:
        message = "failed to revoke an expired grant"
        raise GrantLifecycleError(message) from error
    _logger.debug("revoked expired grant %s", grant_id)


async def list_expired_unrevoked(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> list[str]:
    """``GET /internal/grants/expired-unrevoked`` — идентификаторы истёкших
    доступов, которые ещё не отмечены отозванными (``expires_at <= now()`` и
    ``revoked_at is null``). Логируется только количество.

    # Raises

    [`GrantLifecycleError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("GET", "/internal/grants/expired-unrevoked")
    except httpx.HTTPError as error:
        message = "failed to list expired grants not yet revoked"
        raise GrantLifecycleError(message) from error
    grant_ids = [str(item["grant_id"]) for item in response.json()]
    _logger.info("listed %d expired grant(s) not yet revoked", len(grant_ids))
    return grant_ids


async def list_pending_people_creates(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> list[PendingPersonCreate]:
    """``GET /internal/people/pending-create`` — заявки на создание учёток,
    которым API записал намерение и ждёт внешнего создания. Порядок задаёт API
    (``created_at``), воркфлоу его не переупорядочивает. Логируется только
    количество, никогда логины, адреса или пароли.

    # Raises

    [`PeopleCreateError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("GET", "/internal/people/pending-create")
    except httpx.HTTPError as error:
        message = "failed to list pending person create requests"
        raise PeopleCreateError(message) from error
    requests = [PendingPersonCreate.model_validate(item) for item in response.json()]
    _logger.info("listed %d pending person create request(s)", len(requests))
    return requests


async def admit_person_create(
    request_id: str,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """Admit the persisted request to the API-owned resource-operation queue."""
    request_id = PendingPersonCreate(request_id=request_id).request_id
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        await endpoint.request(
            "POST", f"/internal/people/{path_segment(request_id)}/resource-operation", json={}
        )
    except httpx.HTTPError:
        raise PeopleCreateError("failed to admit person create request") from None


async def report_person_create_result(
    request_id: str,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> PersonCreateState:
    """Settle from the API's saved operation completion, never worker observations."""
    request_id = PendingPersonCreate(request_id=request_id).request_id
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request(
            "POST",
            f"/internal/people/{path_segment(request_id)}/create-result",
            json={},
        )
    except httpx.HTTPError as cause:
        message = "failed to record the create result of a person request"
        raise PeopleCreateError(message) from cause
    report = PersonCreateReport.model_validate(response.json())
    if report.request_id != request_id:
        raise PeopleCreateError("person create result identity mismatch")
    return report.state


async def list_pending_offboardings(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> list[PendingOffboarding]:
    """``GET /internal/offboarding/pending`` — заявки на отключение человека,
    которые воркер ещё не начинал. Порядок задаёт API (``created_at``), воркфлоу
    его не переупорядочивает. Логируется только количество, никогда имена или
    адреса.

    # Raises

    [`OffboardingError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("GET", "/internal/offboarding/pending")
    except httpx.HTTPError as error:
        message = "failed to list pending offboarding requests"
        raise OffboardingError(message) from error
    requests = [PendingOffboarding.model_validate(item) for item in response.json()["items"]]
    _logger.debug("listed %d pending offboarding request(s)", len(requests))
    return requests


async def mark_offboarding_started(
    request_id: str,
    *,
    temporal_run_id: str,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/offboarding/{id}/started`` — погасить заявку после
    старта воркфлоу, назвав его run id. Идемпотентно на стороне API.

    # Raises

    [`OffboardingError`][] при сетевой ошибке, таймауте или ответе вне 2xx
    (404 — заявки нет, 409 — она уже не ``pending``).
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        await endpoint.request(
            "POST",
            f"/internal/offboarding/{path_segment(request_id)}/started",
            json={"temporal_run_id": temporal_run_id},
        )
    except httpx.HTTPError as error:
        message = f"failed to mark offboarding request {request_id!r} started"
        raise OffboardingError(message) from error
    _logger.debug("marked offboarding request %s started", request_id)


async def check_offboarding_access(
    request_id: str,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> AccessClosureResult:
    """Read ``GET /internal/offboarding/{id}/access-closure`` without mutation.

    # Raises

    [`OffboardingError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request(
            "GET", f"/internal/offboarding/{path_segment(request_id)}/access-closure"
        )
    except httpx.HTTPError as error:
        message = f"failed to check access closure of offboarding request {request_id!r}"
        raise OffboardingError(message) from error
    return AccessClosureResult.model_validate(response.json())


async def load_offboarding_mailboxes(
    request_id: str,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> list[OffboardingMailbox]:
    """``GET /internal/offboarding/{id}/mailboxes`` — неотсутствующие ящики
    человека со ссылками на конфигурацию источника. Логируется только
    количество, никогда адреса.

    # Raises

    [`OffboardingError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request(
            "GET", f"/internal/offboarding/{path_segment(request_id)}/mailboxes"
        )
    except httpx.HTTPError as error:
        message = f"failed to load mailboxes of offboarding request {request_id!r}"
        raise OffboardingError(message) from error
    mailboxes = [OffboardingMailbox.model_validate(item) for item in response.json()["items"]]
    _logger.debug("loaded %d mailbox(es) for offboarding request %s", len(mailboxes), request_id)
    return mailboxes


async def report_offboarding_result(  # noqa: PLR0913 — сигнатуру задаёт контракт отчёта
    request_id: str,
    *,
    ok: bool,
    error: str | None,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/offboarding/{id}/result`` — терминальный исход заявки
    (``completed``/``failed``). Идемпотентно на стороне API; логируется только
    идентификатор и флаг, никогда текст ошибки: он может цитировать чужую
    систему.

    # Raises

    [`OffboardingError`][] при сетевой ошибке, таймауте или ответе вне 2xx
    (404 — заявки нет).
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        await endpoint.request(
            "POST",
            f"/internal/offboarding/{path_segment(request_id)}/result",
            json={"ok": ok, "error": error},
        )
    except httpx.HTTPError as cause:
        message = f"failed to record the result of offboarding request {request_id!r}"
        raise OffboardingError(message) from cause
    _logger.debug("recorded offboarding request %s as ok=%s", request_id, ok)


async def report_run(
    report: RunReport,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/runs`` — идемпотентный upsert состояния запуска по
    ``temporal_run_id`` (``internal.rs::report_run``). Логируются только
    идентификатор запуска и состояние, никогда текст ошибки: он может
    цитировать чужую систему.

    # Raises

    [`RunReportingError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        await endpoint.request("POST", "/internal/runs", json=report.model_dump(mode="json"))
    except httpx.HTTPError as error:
        message = f"failed to report run {report.temporal_run_id!r}"
        raise RunReportingError(message) from error
    _logger.debug("reported run %s as %s", report.temporal_run_id, report.status)


async def open_journal_step(
    temporal_run_id: str,
    payload: JournalStepOpen,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> JournalStepOpened:
    """``POST /internal/runs/{temporal_run_id}/journal/open`` — открыть (или
    переиспользовать) шаг/попытку и получить серверный UUID и durable-курсоры.

    Идентичность — ``(temporal_run_id, node_id, phase, attempt)``; точный повтор
    идемпотентен и возвращает тот же ``step_id`` и следующие ординалы.

    # Raises

    [`JournalOpenError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    path = f"/internal/runs/{path_segment(temporal_run_id)}/journal/open"
    try:
        response = await endpoint.request("POST", path, json=payload.model_dump(mode="json"))
    except httpx.HTTPError as error:
        message = f"failed to open journal step for run {temporal_run_id!r}"
        raise JournalOpenError(message) from error
    try:
        opened = JournalStepOpened.model_validate(response.json())
    except Exception as error:  # 2xx с неожиданным телом — отказ, не тихий None
        message = f"journal open for run {temporal_run_id!r} returned an unexpected body"
        raise JournalOpenError(message) from error
    _logger.debug(
        "opened journal step %s attempt %s of run %s",
        opened.step_id,
        opened.attempt_id,
        temporal_run_id,
    )
    return opened


async def close_journal_attempt(  # noqa: PLR0913 — сигнатуру задаёт контракт доставки
    step_id: str,
    attempt: int,
    close: JournalAttemptClose,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/journal/steps/{step_id}/attempts/{attempt}/close`` —
    записать исход попытки (``succeeded``/``failed``/``planned``).

    # Raises

    [`JournalCloseError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    path = f"/internal/journal/steps/{path_segment(step_id)}/attempts/{attempt}/close"
    try:
        await endpoint.request("POST", path, json=close.model_dump(mode="json"))
    except httpx.HTTPError as error:
        message = f"failed to close attempt {attempt} of journal step {step_id!r}"
        raise JournalCloseError(message) from error
    _logger.debug("closed attempt %d of journal step %s as %s", attempt, step_id, close.status)


async def report_run_steps(
    report: RunStepsReport,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """Отчёт о шагах запуска через канонический журнальный путь.

    Шаг запуска (синхронизация, планирование, dry-run) открывается и, если он
    терминален, закрывается теми же ``journal/open`` и ``attempts/close``, что и
    узел действия: ``node_id`` — устойчивое имя стадии (непрозрачная строка,
    не разбирается), ``phase`` — ``execution``. Повтор идемпотентен. Логируются
    только идентификатор запуска и число шагов, никогда ``detail``.

    # Raises

    [`JournalOpenError`][] или [`JournalCloseError`][] при сетевой ошибке,
    таймауте или ответе вне 2xx.
    """
    for step in report.steps:
        if not step.node_id or not step.node_id.strip():
            raise JournalOpenError("journal node identity is unavailable")
        opened = await open_journal_step(
            report.temporal_run_id,
            JournalStepOpen(
                node_id=step.node_id,
                phase="execution",
                name=step.name,
                attempt=step.attempt,
                max_attempts=step.max_attempts,
                started_at=step.started_at,
                # A terminal report may arrive after a running report (or alone).
                # Only stable opening fields participate in its exact retry.
                detail=None,
                inputs=None,
            ),
            api_url=api_url,
            internal_token=internal_token,
            transport=transport,
        )
        if step.status == "running":
            continue
        await close_journal_attempt(
            opened.step_id,
            step.attempt,
            JournalAttemptClose(
                status=step.status,
                finished_at=step.finished_at,
                detail=step.detail,
                inputs=step.inputs,
                outputs=step.outputs,
            ),
            api_url=api_url,
            internal_token=internal_token,
            transport=transport,
        )
    _logger.debug("reported %d step(s) of run %s", len(report.steps), report.temporal_run_id)


async def report_step_logs(
    step_id: str,
    batch: StepLogBatch,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/journal/steps/{step_id}/logs`` — строки лога одной
    попытки шага, идемпотентные по ``(step_id, attempt, seq)``. Логируются
    только размер пачки и номер попытки, никогда ``message``: там может быть
    текст чужой системы.

    # Raises

    [`StepLogDeliveryError`][] при сетевой ошибке, таймауте или ответе вне 2xx
    (404 — нет шага, 400 — невалидный уровень или курсор).
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    path = f"/internal/journal/steps/{path_segment(step_id)}/logs"
    payload = {
        "attempt": batch.attempt,
        "lines": [line.model_dump(mode="json") for line in batch.lines],
    }
    try:
        await endpoint.request("POST", path, json=payload)
    except httpx.HTTPError as error:
        message = f"failed to report logs of journal step {step_id!r}"
        raise StepLogDeliveryError(message) from error
    _logger.debug(
        "reported %d log line(s) of step %s attempt %d",
        len(batch.lines),
        step_id,
        batch.attempt,
    )


async def report_step_tools(
    step_id: str,
    batch: ToolResultBatch,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/journal/steps/{step_id}/tools`` — результаты запусков
    инструментов одной попытки шага, идемпотентные по
    ``(step_id, attempt, invocation)``. Логируются только размер пачки и номер
    попытки, никогда ``stdout``/``stderr``: там текст чужой системы.

    # Raises

    [`ToolResultCleanupGoneError`][] при 410 (попытка очищена — терминально, повтор
    не воскрешает данные), [`ToolResultDeliveryError`][] при прочей сетевой
    ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    path = f"/internal/journal/steps/{path_segment(step_id)}/tools"
    payload = {
        "attempt": batch.attempt,
        "results": [result.model_dump(mode="json") for result in batch.results],
    }
    try:
        await endpoint.request("POST", path, json=payload)
    except httpx.HTTPStatusError as error:
        if error.response.status_code == HTTPStatus.GONE:
            message = f"tool results of journal step {step_id!r} were cleaned"
            raise ToolResultCleanupGoneError(message) from error
        message = f"failed to report tool results of journal step {step_id!r}"
        raise ToolResultDeliveryError(message) from error
    except httpx.HTTPError as error:
        message = f"failed to report tool results of journal step {step_id!r}"
        raise ToolResultDeliveryError(message) from error
    _logger.debug(
        "reported %d tool result(s) of step %s attempt %d",
        len(batch.results),
        step_id,
        batch.attempt,
    )


async def list_cancel_requested_runs(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> list[CancelRequestedRun]:
    """``GET /internal/runs/cancel-requested`` — запуски, отмену которых
    запросили из портала и которые ещё выполняются. Логируется только
    количество, никогда идентификаторы.

    # Raises

    [`RunCancelError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("GET", "/internal/runs/cancel-requested")
    except httpx.HTTPError as error:
        message = "failed to list runs with a requested cancellation"
        raise RunCancelError(message) from error
    runs = [CancelRequestedRun.model_validate(item) for item in response.json()]
    _logger.debug("listed %d run(s) with a requested cancellation", len(runs))
    return runs


async def report_run_canceled(
    run_id: str,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/runs/{id}/canceled`` — зафиксировать подтверждённую
    Temporal отмену. Идемпотентно на стороне API; вызывается только после
    успешного ``cancel()``, никогда вместо него.

    # Raises

    [`RunCancelError`][] при сетевой ошибке, таймауте или ответе вне 2xx
    (404 — запуск неизвестен API).
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        await endpoint.request("POST", f"/internal/runs/{path_segment(run_id)}/canceled")
    except httpx.HTTPError as error:
        message = f"failed to record run {run_id!r} as canceled"
        raise RunCancelError(message) from error
    _logger.debug("recorded run %s as canceled", run_id)


async def list_pending_template_runs(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> list[TemplateRunRequest]:
    """``GET /internal/template-runs/pending`` — заявки на запуск шаблона,
    которые воркер ещё не начинал, настоящие и dry-run alike. Поле ``dry_run``
    заявки решает путь: ``true`` — ядро интерпретатора исполняется в процессе
    (``template_activities._apply_dry_run_request``) без вызова обработчиков,
    ``false`` — стартует воркфлоу.

    # Raises

    [`TemplateRunError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("GET", "/internal/template-runs/pending")
    except httpx.HTTPError as error:
        message = "failed to list pending template runs"
        raise TemplateRunError(message) from error
    requests = [TemplateRunRequest.model_validate(item) for item in response.json()["requests"]]
    _logger.debug("listed %d pending template run(s)", len(requests))
    return requests


async def freeze_dry_run_result(
    request_id: str,
    result: DryRunResult,
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> DryRunResult:
    """Stage the terminal result; only the API's canonical response is deliverable."""
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request(
            "POST",
            f"/internal/template-runs/{path_segment(request_id)}/dry-result",
            json=result.model_dump(mode="json"),
        )
        return DryRunResult.model_validate(response.json())
    except (httpx.HTTPError, ValueError) as error:
        message = f"failed to freeze dry-run request {request_id!r}"
        raise TemplateRunError(message) from error


async def mark_template_run_started(
    run_id: str,
    *,
    temporal_run_id: str,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/template-runs/{id}/started`` — погасить заявку после
    старта воркфлоу, назвав его run id. Идемпотентно на стороне API.

    # Raises

    [`TemplateRunError`][] при сетевой ошибке, таймауте или ответе вне 2xx
    (404 — заявки нет, 409 — она уже не ``pending``).
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        await endpoint.request(
            "POST",
            f"/internal/template-runs/{path_segment(run_id)}/started",
            json={"temporal_run_id": temporal_run_id},
        )
    except httpx.HTTPError as error:
        message = f"failed to mark template run {run_id!r} started"
        raise TemplateRunError(message) from error
    _logger.debug("marked template run %s started", run_id)


async def mark_template_run_finished(  # noqa: PLR0913 — сигнатуру задаёт контракт отчёта
    run_id: str,
    *,
    status: str,
    error: str | None,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/template-runs/{id}/finished`` — терминальный исход
    заявки. Идемпотентно на стороне API; логируется только идентификатор и
    состояние, никогда текст ошибки: он может цитировать чужую систему.

    # Raises

    [`TemplateRunError`][] при сетевой ошибке, таймауте или ответе вне 2xx
    (404 — заявки нет, 400 — неизвестный статус).
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        await endpoint.request(
            "POST",
            f"/internal/template-runs/{path_segment(run_id)}/finished",
            json={"status": status, "error": error},
        )
    except httpx.HTTPError as exc:
        message = f"failed to mark template run {run_id!r} finished"
        raise TemplateRunError(message) from exc
    _logger.debug("marked template run %s finished as %s", run_id, status)


async def list_template_schedules(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> list[TemplateScheduleRecord]:
    """``GET /internal/template-schedules`` — определения расписаний шаблона,
    которые сверка приводит к Temporal.

    # Raises

    [`TemplateScheduleError`][] при сетевой ошибке, таймауте или ответе вне 2xx.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("GET", "/internal/template-schedules")
    except httpx.HTTPError as error:
        message = "failed to list template schedules"
        raise TemplateScheduleError(message) from error
    records = [TemplateScheduleRecord.model_validate(item) for item in response.json()]
    _logger.debug("listed %d template schedule(s)", len(records))
    return records


async def request_scheduled_run(
    schedule_id: str,
    *,
    fire_key: str,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> None:
    """``POST /internal/template-schedules/{id}/request`` — поставить заявку на
    прогон шаблона по тику расписания. ``fire_key`` — run id воркфлоу: API
    идемпотентен по нему, поэтому повтор activity не ставит вторую заявку.

    # Raises

    [`ScheduledRunRefusedError`][] — терминальный 404/409 (расписание исчезло,
    выключено или у шаблона нет опубликованной версии): activity логирует и не
    повторяет. [`TemplateScheduleError`][] — всё прочее, Temporal повторяет.
    """
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        await endpoint.request(
            "POST",
            f"/internal/template-schedules/{path_segment(schedule_id)}/request",
            json={"fire_key": fire_key},
        )
    except httpx.HTTPStatusError as error:
        if error.response.status_code in (HTTPStatus.NOT_FOUND, HTTPStatus.CONFLICT):
            message = f"the request for schedule {schedule_id!r} was refused"
            raise ScheduledRunRefusedError(message) from error
        message = f"failed to request a run of schedule {schedule_id!r}"
        raise TemplateScheduleError(message) from error
    except httpx.HTTPError as error:
        message = f"failed to request a run of schedule {schedule_id!r}"
        raise TemplateScheduleError(message) from error
    _logger.debug("requested a run of schedule %s", schedule_id)


def secret_resolver(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> SecretResolver:
    """``SecretResolver`` для ``ActionContext`` поверх ``fetch_secret``."""

    async def resolve(ref: SecretRef) -> Secret:
        return await fetch_secret(
            secret_ref_name(str(ref)),
            api_url=api_url,
            internal_token=internal_token,
            transport=transport,
        )

    return resolve


class DueDecisionWait(BaseModel):
    """Decision wait needing workflow signal wakeup."""

    wait_id: str
    revision: int
    status: str
    temporal_workflow_id: str
    temporal_run_id: str


async def list_due_decisions(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> list[DueDecisionWait]:
    """Fetch decision waits ready for Temporal signal wakeup."""
    endpoint = _Endpoint(api_url, internal_token, transport)
    try:
        response = await endpoint.request("GET", "/internal/run-decisions/due")
    except httpx.HTTPError as error:
        message = "failed to list due decision waits"
        raise InternalApiError(message) from error
    return [DueDecisionWait.model_validate(item) for item in response.json()]


async def iter_wakeup_events(
    *,
    api_url: str,
    internal_token: str,
    transport: httpx.AsyncBaseTransport | None = None,
) -> AsyncIterator[str]:
    """Stream wakeup topics from ``GET /internal/events/wakeups`` SSE."""
    url = f"{api_url.rstrip('/')}/internal/events/wakeups"
    headers = {
        "Authorization": f"Bearer {internal_token}",
        "Accept": "text/event-stream",
    }
    timeout = httpx.Timeout(connect=10.0, read=60.0, write=10.0, pool=10.0)
    async with (
        _client_scope(transport, timeout_seconds=None) as client,
        client.stream("GET", url, headers=headers, timeout=timeout) as response,
    ):
        response.raise_for_status()
        event_name = ""
        data_lines: list[str] = []
        async for line in response.aiter_lines():
            if not line:
                if data_lines and event_name in ("", "wakeup"):
                    payload = "\n".join(data_lines)
                    try:
                        parsed = json_lib.loads(payload)
                        topic = parsed.get("topic")
                        if isinstance(topic, str) and topic:
                            yield topic
                    except json_lib.JSONDecodeError:
                        pass
                event_name = ""
                data_lines.clear()
                continue
            if line.startswith(":"):
                continue
            if line.startswith("event:"):
                event_name = line[6:].strip()
            elif line.startswith("data:"):
                data_lines.append(line[5:].strip())
