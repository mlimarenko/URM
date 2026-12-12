"""Управляемая мутация ресурса: единственный вызов действия провайдера в прогоне.

Граф не несёт ни значений операции, ни конфигурации источника: в узле
остаётся ``operation_id``, а план, права, аренда и повтор принадлежат API.
Поэтому провайдерское действие ресурса вызывается только отсюда — в
``template_activities`` оно отвергается закрыто (``_pinned_action``).

Порядок один: аренда (claim) → сверка замороженной идентичности и живое
чтение цели → один вызов ``ActionSpec.invoke`` с ключом идемпотентности
``resource-operation:<id>`` → проекция результата → запись итога (complete).
Ошибка до вызова — безопасный отказ с записанным кодом; ошибка после —
``effect_unknown`` и неповторяемая ошибка activity: второй эффект не
запускается автоматически, расхождение разбирает человек.
"""

from __future__ import annotations

import asyncio
import logging
from dataclasses import dataclass, replace
from typing import Any
from uuid import UUID

from pydantic import BaseModel, ValidationError
from temporalio import activity
from temporalio.exceptions import ApplicationError

from urm_worker.internal_api import (
    ClaimedResourceOperation,
    CompletedResourceOperation,
    FailedResourcePlan,
    InternalApiError,
    ReadyResourcePlan,
    ResourceOperationClaim,
    ResourceOperationEndpoint,
    ResourcePlanningEndpoint,
)
from urm_worker.plugins import (
    ActionContext,
    ActionSpec,
    Secret,
    SecretRef,
    SecretResolver,
    find_action,
)
from urm_worker.plugins.loader import (
    PluginLoadError,
    ResourceProviderPin,
    select_resource_provider,
)
from urm_worker.plugins.resources import (
    ResourceActionInput,
    ResourceCollectionTarget,
    ResourceError,
    ResourceErrorCode,
    ResourceExecutionReceipt,
    ResourceGetRequest,
    ResourceObject,
    ResourceOperationIntent,
    ResourceOperationRequest,
    ResourceOperationResult,
    ResourceOperationSpec,
    ResourcePlanReceipt,
    ResourceProviderSpec,
    ResourceRef,
    dispatch_resource_read,
    sanitize_operation_result,
    validate_operation,
    verify_resource_expectations,
    verify_resource_readback,
)

_LOGGER = logging.getLogger(__name__)

#: Единственное действие графа, которое приводит к мутации ресурса. API сверяет
#: с ним закрепление обёртки, воркер — связывает callback и закрепление.
RESOURCE_EXECUTE_ACTION = "resource.execute"
RESOURCE_PLAN_ACTION = "resource.plan"
PLANNING_TIMEOUT_SECONDS = 35.0
PLANNING_INTERVAL_SECONDS = 1.0

#: Предел одного вызова провайдера: дольше держать аренду без ответа нельзя.
INVOCATION_TIMEOUT_SECONDS = 60.0

#: Предел живого чтения цели до эффекта: чтение не эффект, поэтому истечение —
#: безопасный ``timeout``, и аренда не висит до отмены всей activity.
TARGET_READ_TIMEOUT_SECONDS = 10.0

_IDEMPOTENCY_PREFIX = "resource-operation:"

#: Эффекты, которым нужна версия цели и живое чтение перед записью.
_VERSIONED_EFFECTS = frozenset({"write", "destructive"})


@dataclass(frozen=True)
class ProcessResourcePlanning:
    """Wait for the API-owned plan without invoking a provider from this activity."""

    endpoint: ResourcePlanningEndpoint

    async def __call__(self, intent: ResourceOperationIntent) -> ResourcePlanReceipt:
        operation_id: UUID | None = None
        try:
            async with asyncio.timeout(PLANNING_TIMEOUT_SECONDS):
                while True:
                    response = await self.endpoint.plan(intent)
                    if operation_id is None:
                        operation_id = response.operation_id
                    elif response.operation_id != operation_id:
                        raise ApplicationError(
                            "Resource planning identity changed.",
                            type="ResourcePlanningConflict",
                            non_retryable=True,
                        )
                    if isinstance(response, ReadyResourcePlan):
                        return ResourcePlanReceipt(operation_id=operation_id, plan=response.plan)
                    if isinstance(response, FailedResourcePlan):
                        raise ApplicationError(
                            f"Resource planning failed: {response.error.code}.",
                            type="ResourcePlanningFailed",
                            non_retryable=True,
                        )
                    if activity.in_activity():
                        activity.heartbeat()
                    await asyncio.sleep(PLANNING_INTERVAL_SECONDS)
        except TimeoutError:
            raise ApplicationError(
                "Resource planning timed out.", type="ResourcePlanningTimeout", non_retryable=True
            ) from None
        except InternalApiError:
            raise ApplicationError(
                "Resource planning is unavailable.",
                type="ResourcePlanningUnavailable",
                non_retryable=True,
            ) from None


def require_managed_resource_action(spec: ActionSpec) -> None:
    """Провайдерское действие ресурса исполняется только управляемой операцией."""
    if issubclass(spec.inputs, ResourceActionInput):
        raise ApplicationError(
            "Действие ресурса выполняется только управляемой операцией ресурса.",
            type="ManagedResourceOperationRequired",
            non_retryable=True,
        )


@dataclass(frozen=True)
class _PreparedOperation:
    """Сверенный план: закреплённое действие провайдера и его конфигурация."""

    spec: ActionSpec
    config: BaseModel
    operation: ResourceOperationSpec


@dataclass(frozen=True)
class ProcessResourceOperation:
    """Выполнить операцию по её аренде; ничего не решать за API и провайдера."""

    endpoint: ResourceOperationEndpoint
    ctx: ActionContext

    async def __call__(self, operation_id: UUID) -> ResourceExecutionReceipt:
        if not isinstance(operation_id, UUID):
            raise ApplicationError(
                "Resource operation requires its durable operation id.",
                type="ResourceOperationRefused",
                non_retryable=True,
            )
        claim = await self._claim(operation_id)
        if isinstance(claim, CompletedResourceOperation):
            try:
                return ResourceExecutionReceipt(**claim.result.model_dump(), ref=claim.ref)
            except ValidationError:
                raise _uncertain_error("the recorded result is not usable") from None
        try:
            prepared = await self._prepare(claim)
        except ResourceError as failure:
            raise await self._record_failure(claim, failure.code) from None
        return await self._apply(claim, prepared)

    async def _claim(self, operation_id: UUID) -> ResourceOperationClaim:
        """Аренда выдаётся API; до эффекта повтор запроса безопасен."""
        try:
            return await self.endpoint.claim(operation_id)
        except InternalApiError:
            raise ApplicationError(
                "Resource operation claim is unproved; nothing was applied.",
                type="ResourceOperationClaimFailed",
            ) from None

    async def _prepare(self, claim: ClaimedResourceOperation) -> _PreparedOperation:
        """Сверить всё до эффекта: аренду, источник, схему, код и цель."""
        if self.endpoint.pin.name != RESOURCE_EXECUTE_ACTION:
            raise ResourceError("unsupported")
        request = claim.request
        if request.target.ref.source_id != claim.source_id:
            raise ResourceError("invalid_request")
        if claim.config.get("allow_writes") is not True:
            raise ResourceError("permission_denied")
        operation = _managed_operation(claim.resource_spec, request)
        if operation.action != claim.action.name:
            raise ResourceError("identity_mismatch")
        spec, config = _pinned_resource_action(claim)
        await self._verify_target(claim, operation)
        return _PreparedOperation(spec=spec, config=config, operation=operation)

    async def _verify_target(
        self,
        claim: ClaimedResourceOperation,
        operation: ResourceOperationSpec,
    ) -> None:
        """Запись объекта требует версии и живой цели; создание — нет.

        Живое чтение идёт единственным путём чтения ресурсов: он сам отвергает
        чужую ссылку и снапшот, здесь остаются операции цели и версия.
        Чтение ограничено собственным сроком; окончательное состояние аренды
        определяет записанный ответ API, а не локальный исход чтения.
        Создание в коллекции не имеет существующего объекта, поэтому живого
        чтения не делает: идентичность новой сущности даёт только результат."""
        target = claim.request.target
        if (
            isinstance(target, ResourceCollectionTarget)
            or operation.effect not in _VERSIONED_EFFECTS
        ):
            return
        live = await self._read_target(claim)
        if claim.request.operation not in live.supported_operations:
            raise ResourceError("unsupported")
        verify_resource_expectations(claim.request, live)

    async def _read_target(self, claim: ClaimedResourceOperation) -> ResourceObject:
        target = claim.request.target
        if isinstance(target, ResourceCollectionTarget):
            raise ResourceError("invalid_request")
        try:
            async with asyncio.timeout(TARGET_READ_TIMEOUT_SECONDS):
                live = await dispatch_resource_read(
                    pin=_provider_pin(claim),
                    ctx=self._scoped_context(claim),
                    config=claim.config,
                    request=ResourceGetRequest(ref=target.ref),
                )
        except TimeoutError:
            raise ResourceError("timeout") from None
        if not isinstance(live, ResourceObject):
            raise ResourceError("invalid_provider_response")
        return live

    def _scoped_context(self, claim: ClaimedResourceOperation) -> ActionContext:
        """Секреты операции разрешает её аренда, а не глобальное хранилище.

        Единственный путь: ``scoped_secret_resolver`` проверяет прогон, аренду и
        идентичность операции. Запасного резолвера из ``ActionContext`` здесь нет
        ни для одной ветки — иначе вызывающий выбирал бы чужой секрет по имени."""
        return replace(
            self.ctx,
            secret_resolver=_resource_secret_resolver(self.endpoint.scoped_secret_resolver(claim)),
        )

    async def _apply(
        self,
        claim: ClaimedResourceOperation,
        prepared: _PreparedOperation,
    ) -> ResourceExecutionReceipt:
        """Один вызов провайдера; итог записывается до возврата результата."""
        ctx = replace(
            self._scoped_context(claim),
            idempotency_key=f"{_IDEMPOTENCY_PREFIX}{claim.operation_id}",
        )
        payload: dict[str, Any] = {
            "request": claim.request.model_dump(mode="json"),
            "config": prepared.config.model_dump(mode="json"),
        }
        try:
            async with asyncio.timeout(INVOCATION_TIMEOUT_SECONDS):
                invoked = await prepared.spec.invoke(ctx, payload)
        except ResourceError as failure:
            # A resolver may be called after an effect; only a provider's
            # explicit precondition conflict proves no mutation occurred.
            if failure.code not in {"conflict", "unsupported"}:
                raise await self._uncertain(
                    claim, "the provider reported an unknown effect"
                ) from None
            raise await self._record_failure(claim, failure.code) from None
        except Exception:
            # Provider text may carry private data and never leaves this boundary.
            raise await self._uncertain(claim, "the provider invocation did not complete") from None
        if not isinstance(invoked, ResourceOperationResult):
            raise await self._uncertain(
                claim, "the provider returned another output type"
            ) from None
        try:
            result = sanitize_operation_result(claim.resource_spec, claim.request, invoked)
            if prepared.operation.guarantee == "observed_precondition":
                readback = await self._read_target(claim)
                readback = verify_resource_readback(claim.resource_spec, claim.request, readback)
                result = result.model_copy(update={"resource": readback})
        except Exception:
            raise await self._uncertain(claim, "the provider result is not usable") from None
        try:
            completion = await self.endpoint.complete(
                claim.operation_id, lease_id=claim.lease_id, result=result, error=None
            )
            if completion.status == "unknown":
                raise _uncertain_error("the recorded effect is unknown")
            if completion.status == "failed":
                assert completion.error is not None
                raise _failed(completion.error.code)
            if completion.result is None:
                raise InternalApiError("missing completion result")
            authoritative = sanitize_operation_result(
                claim.resource_spec, claim.request, completion.result
            )
            if authoritative != result:
                raise InternalApiError("completion result mismatch")
            return _successful_receipt(claim, authoritative, completion.ref)
        except InternalApiError:
            raise _uncertain_error("the applied result could not be recorded") from None
        except ResourceError:
            raise _uncertain_error("the recorded result is not usable") from None

    async def _record_failure(
        self, claim: ClaimedResourceOperation, code: ResourceErrorCode
    ) -> ApplicationError:
        """Report only the API's persisted failure classification."""
        try:
            completion = await self.endpoint.complete(
                claim.operation_id, lease_id=claim.lease_id, result=None, error=code
            )
        except InternalApiError:
            _LOGGER.warning("resource operation failure could not be recorded")
            return _uncertain_error("the failure could not be recorded")
        if completion.status == "failed" and completion.error is not None:
            return _failed(completion.error.code)
        return _uncertain_error("the recorded effect is unknown")

    async def _uncertain(self, claim: ClaimedResourceOperation, reason: str) -> ApplicationError:
        """Эффект мог произойти: записать ``effect_unknown`` и не повторять."""
        recorded = await self._record_failure(claim, "effect_unknown")
        if recorded.type == "ResourceEffectUncertain":
            return _uncertain_error(reason)
        return recorded


def _successful_receipt(
    claim: ClaimedResourceOperation, result: ResourceOperationResult, identity: ResourceRef | None
) -> ResourceExecutionReceipt:
    if isinstance(claim.request.target, ResourceCollectionTarget):
        expected = result.resource.ref if result.resource else None
    else:
        expected = claim.request.target.ref
    if expected is None or identity != expected:
        raise InternalApiError("completion identity mismatch")
    return ResourceExecutionReceipt(**result.model_dump(), ref=expected)


def _managed_operation(
    spec: ResourceProviderSpec, request: ResourceOperationRequest
) -> ResourceOperationSpec:
    """Схема операции, которую исполняет воркер; доступ идёт своим владельцем."""
    operation = validate_operation(spec, request)
    if operation.managed_by == "access" or operation.effect == "access":
        raise ResourceError("unsupported")
    return operation


def _pinned_resource_action(claim: ClaimedResourceOperation) -> tuple[ActionSpec, BaseModel]:
    """Keep generic-action type checks outside the shared provider selector."""
    provider = select_resource_provider(_provider_pin(claim))
    if claim.action.content_digest != claim.content_digest:
        raise ResourceError("identity_mismatch")
    try:
        spec = find_action(claim.action.name, expected=claim.action)
    except PluginLoadError:
        raise ResourceError("identity_mismatch") from None
    except LookupError:
        raise ResourceError("unsupported") from None
    if (
        not issubclass(spec.inputs, ResourceActionInput)
        or spec.outputs is not ResourceOperationResult
        or spec.form_check
        or not _owns_config(spec, provider.config_schema)
    ):
        raise ResourceError("unsupported")
    try:
        config = provider.config_schema.model_validate(claim.config)
    except ValidationError:
        raise ResourceError("invalid_request") from None
    return spec, config


def _provider_pin(claim: ClaimedResourceOperation) -> ResourceProviderPin:
    return ResourceProviderPin(
        package=claim.action.package,
        kind=claim.kind,
        content_digest=claim.content_digest,
        resource_spec=claim.resource_spec,
    )


def _owns_config(spec: ActionSpec, schema: type[BaseModel]) -> bool:
    field = spec.inputs.model_fields.get("config")
    return field is not None and field.annotation is schema


def _resource_secret_resolver(scoped: SecretResolver) -> SecretResolver:
    """Translate resolver failures; invocation timing still determines effect certainty."""

    async def resolve(ref: SecretRef) -> Secret:
        try:
            return await scoped(ref)
        except InternalApiError:
            raise ResourceError("invalid_secret") from None

    return resolve


def _failed(code: ResourceErrorCode) -> ApplicationError:
    return ApplicationError(
        f"Resource operation failed: {code}.",
        type="ResourceOperationFailed",
        non_retryable=True,
    )


def _uncertain_error(reason: str) -> ApplicationError:
    return ApplicationError(
        f"Resource operation effect is unknown ({reason}); reconciliation is required.",
        type="ResourceEffectUncertain",
        non_retryable=True,
    )
