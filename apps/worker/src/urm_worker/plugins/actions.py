"""``@action``: регистрирует обработчик действия плагина вместе с его
pydantic-схемами входа/выхода, точкой отмены и примером ответа для dry-run.

Само декорирование не проверяет вызов — валидация происходит в
``ActionSpec.invoke``, единственном пути вызвать обработчик через SDK: сырой
вход всегда проходит через ``inputs.model_validate``, а результат — через
``outputs.model_validate``, если обработчик не вернул уже готовый экземпляр.
"""

from __future__ import annotations

import logging
import time
from collections.abc import Awaitable, Callable, Mapping
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Literal, Self

from pydantic import BaseModel, ConfigDict, Field, ValidationError, model_validator

from urm_worker.metrics import Outcome, record_plugin_duration

if TYPE_CHECKING:
    from urm_worker.plugins.context import ActionContext

_ACTION_SPEC_ATTR = "__urm_action_spec__"
_logger = logging.getLogger(__name__)
MAX_FORM_CHECK_ISSUES = 32


class FormCheckIssue(BaseModel):
    """Bounded diagnostic tied to an action input, without provider text."""

    model_config = ConfigDict(extra="forbid", strict=True)
    input_path: str = Field(max_length=512, pattern=r"^(?:/(?:[^~/\x00-\x1f]|~[01])+)+$")
    reason_code: Literal["occupied", "invalid", "unavailable"]


class FormCheckResult(BaseModel):
    """The only output contract eligible for a read-only form check."""

    model_config = ConfigDict(extra="forbid", strict=True)
    valid: bool
    issues: list[FormCheckIssue] = Field(max_length=MAX_FORM_CHECK_ISSUES)

    def _validate_consistency(self) -> Self:
        if self.valid != (not self.issues):
            raise ValueError("form check validity must agree with its issues")
        paths = [(issue.input_path, issue.reason_code) for issue in self.issues]
        if len(paths) != len(set(paths)):
            raise ValueError("form check issues must be unique")
        return self

    _consistent = model_validator(mode="after")(_validate_consistency)


def _check_result(result: object, inputs: BaseModel) -> FormCheckResult:
    try:
        checked = FormCheckResult.model_validate(
            result.model_dump() if isinstance(result, BaseModel) else result
        )
        values = inputs.model_dump()
        for issue in checked.issues:
            current: Any = values
            for segment in issue.input_path.split("/")[1:]:
                key = segment.replace("~1", "/").replace("~0", "~")
                if isinstance(current, dict):
                    current = current[key]
                elif isinstance(current, list) and key.isascii() and key.isdecimal():
                    current = current[int(key)]
                else:
                    raise ValueError("invalid input path")
        return checked
    except (ValidationError, KeyError, IndexError, ValueError):
        # Provider output may contain private data; only the fixed contract error
        # leaves this boundary, never a validation error echoing its input.
        raise ValueError("form check returned an invalid result") from None


@dataclass(frozen=True)
class ActionSpec:
    """Всё, что манифест знает об одном действии плагина."""

    name: str
    inputs: type[BaseModel]
    outputs: type[BaseModel]
    handler: Callable[[ActionContext, BaseModel], Awaitable[BaseModel]]
    undo: str | None = None
    example_output: Mapping[str, Any] | None = None
    provider: str | None = None
    form_check: bool = False

    def __post_init__(self) -> None:
        if type(self.form_check) is not bool:
            raise ValueError("form_check must be an explicit boolean")
        if self.form_check and (self.outputs is not FormCheckResult or self.undo is not None):
            raise ValueError("form checks require FormCheckResult outputs and no undo")

    async def invoke(
        self,
        ctx: ActionContext,
        raw_input: Mapping[str, Any],
        *,
        dry_run: bool = False,
    ) -> BaseModel:
        """Провалидировать вход, вызвать обработчик, провалидировать выход.

        ``dry_run`` — единственная точка подстановки: обработчик не вызывается
        вовсе, а возвращается ``example_output`` манифеста, провалидированный
        против объявленных ``outputs``. Тот же ``invoke`` обслуживает и ``undo``
        (``template_activities.run_compensation``), поэтому подстановка покрывает
        компенсацию, а не только прямой узел; и поскольку обработчик не вызван,
        ``ctx.secret`` в dry-run не разрешается (см. ``plugins/context.py``).

        Строка лога ниже называет только имя действия и ключ идемпотентности —
        никогда сырой вход, который может нести ``SecretRef``/пароль (см.
        ``test_plugin_actions.py::test_invoking_an_action_never_logs_the_raw_input``
        — секрет не должен появиться в логе вызова).

        Длительность меряется здесь же: это единственная точка вызова любого
        действия плагина, поэтому метрика покрывает и прямой узел, и компенсацию.
        Значение входа и секреты в атрибуты не попадают — только имя действия."""
        started = time.perf_counter()
        outcome: Outcome = "ok"
        try:
            return await self._invoke(ctx, raw_input, dry_run=dry_run)
        except BaseException:
            outcome = "error"
            raise
        finally:
            record_plugin_duration(self.name, time.perf_counter() - started, outcome=outcome)

    async def _invoke(
        self,
        ctx: ActionContext,
        raw_input: Mapping[str, Any],
        *,
        dry_run: bool,
    ) -> BaseModel:
        _logger.debug("invoking action %s (idempotency_key=%s)", self.name, ctx.idempotency_key)
        parsed_input = self.inputs.model_validate(raw_input)
        if dry_run:
            if self.form_check:
                raise ValueError("form checks cannot claim availability in dry-run")
            return self._example_result()
        result = await self.handler(ctx, parsed_input)
        if self.form_check:
            return _check_result(result, parsed_input)
        if isinstance(result, self.outputs):
            return result
        return self.outputs.model_validate(result)

    def _example_result(self) -> BaseModel:
        """``example_output``, провалидированный схемой ``outputs``.

        Отсутствие примера и пример, не соответствующий схеме, — один и тот же
        отказ: трасса dry-run не имеет права описывать выход, который боевой
        путь отверг бы (``invoke`` валидирует результат обработчика тем же
        ``outputs.model_validate``)."""
        if self.example_output is None:
            message = f"действие '{self.name}': example_output не объявлен для dry-run"
            raise ValueError(message)
        try:
            return self.outputs.model_validate(dict(self.example_output))
        except ValidationError as error:
            message = f"действие '{self.name}': example_output не соответствует outputs: {error}"
            raise ValueError(message) from error


# SDK declares schemas, undo, example and explicit check capability.
def action(  # noqa: PLR0913
    name: str,
    *,
    inputs: type[BaseModel],
    outputs: type[BaseModel],
    undo: str | None = None,
    example_output: Mapping[str, Any] | None = None,
    form_check: bool = False,
) -> Callable[
    [Callable[[ActionContext, Any], Awaitable[BaseModel]]],
    Callable[[ActionContext, Any], Awaitable[BaseModel]],
]:
    """Пометить async-функцию как обработчик действия ``name``.

    ``example_output`` — пример ответа для dry-run (см. docs/ru/connectors.md); он не
    валидируется здесь как экземпляр ``outputs`` — это ответственность UI/
    ассистента, которые его читают (за пределами этого модуля).
    """

    def decorator(
        fn: Callable[[ActionContext, Any], Awaitable[BaseModel]],
    ) -> Callable[[ActionContext, Any], Awaitable[BaseModel]]:
        spec = ActionSpec(
            name=name,
            inputs=inputs,
            outputs=outputs,
            handler=fn,
            undo=undo,
            example_output=example_output,
            form_check=form_check,
        )
        setattr(fn, _ACTION_SPEC_ATTR, spec)
        return fn

    return decorator


def action_spec(fn: Callable[..., Any]) -> ActionSpec | None:
    """Достать ``ActionSpec`` у функции, помеченной ``@action`` — иначе ``None``."""
    spec = getattr(fn, _ACTION_SPEC_ATTR, None)
    if spec is None:
        return None
    if not isinstance(spec, ActionSpec):
        message = f"{fn!r} несёт {_ACTION_SPEC_ATTR}, но это не ActionSpec: {spec!r}"
        raise TypeError(message)
    return spec
