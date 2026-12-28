"""Детерминированный воркфлоу одного прогона шаблона по графу.

Воркфлоу исполняет снимок графа узел за узлом, а всю сеть и работу с
каталогом/почтой делает activity ``execute_action``: воркфлоу не ходит в API,
не читает время из системы и не бросает монетку. Время берётся только из
``workflow.now()``, ожидание — из ``workflow.sleep``, каждый шаг — из
``workflow.execute_activity``.

Границы этого прохода:

- ``subflow`` — только ядро: входы рендерятся, узел отмечается в трассе, и
  ветка идёт дальше. Дочерний шаблон не резолвится и не стартует;
- ``approval`` открывает durable-ожидание решения в API (approve/reject) и
  читает его состояние; сигналов ``approve`` в воркфлоу нет;
- ``on_fail`` применяется: ``rollback`` компенсирует выполненные действия,
  ``pause`` открывает такое же durable-ожидание (resume/skip), ``continue``
  продолжает ветку, ``fail`` (по умолчанию) завершает прогон без компенсации;
- контекст выражений знает ``vars`` (замороженные установочные переменные
  снимка), ``form`` (переменные формы запуска) и ``run``; объекта ``person``
  в нём нет.

Решение человека живёт в API: воркфлоу открывает ожидание с номером визита
узла (occurrence), опрашивает его детерминированным таймером и подтверждает
потребление перед переходом. Сигнал ``cancel`` остаётся единственным
управляющим сигналом прогона и отменяет ожидание решения.

Помощники отчёта и текста ошибки живут здесь, а не в ``workflows.py``: модуль
воркфлоу импортирует этот модуль, и обратный импорт замкнул бы цикл.
"""

from __future__ import annotations

import asyncio
import copy
from collections.abc import Awaitable, Callable, Mapping
from contextlib import suppress
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from typing import Any, Literal, NoReturn, cast

from temporalio import workflow
from temporalio.common import RetryPolicy
from temporalio.exceptions import (
    ActivityError,
    ApplicationError,
    CancelledError,
    ChildWorkflowError,
    WorkflowAlreadyStartedError,
)
from temporalio.workflow import ActivityCancellationType, ChildWorkflowCancellationType

from urm_worker.graph import (
    ActionNode,
    ApprovalNode,
    ConditionNode,
    Edge,
    FormNode,
    Graph,
    JoinNode,
    ParallelNode,
    RetrySpec,
    SetNode,
    SubflowNode,
    WaitNode,
    parse_delay,
)
from urm_worker.run_contract import (
    ADMISSION_UNAVAILABLE,
    CHECK_RUN_CANCEL_REQUEST_ACTIVITY,
    REPORT_RUN_ACTIVITY,
    REPORT_RUN_STEPS_ACTIVITY,
    RunReport,
    RunStatus,
    RunStep,
    RunStepsReport,
    admit_run,
)
from urm_worker.sync_contract import ACTIVITY_TIMEOUT
from urm_worker.template_contract import (
    ACTION_HEARTBEAT_TIMEOUT,
    COMPENSATE_ACTION_ACTIVITY,
    COMPLETE_RUN_DECISION_ACTIVITY,
    COMPLETE_RUN_FORM_ACTIVITY,
    DECISION_POLL_INTERVAL,
    DECISION_SIGNAL_FALLBACK_INTERVAL,
    EXECUTE_ACTION_ACTIVITY,
    FINISH_TEMPLATE_RUN_ACTIVITY,
    GET_RUN_DECISION_ACTIVITY,
    GET_RUN_FORM_ACTIVITY,
    MARK_TEMPLATE_RUN_STARTED_ACTIVITY,
    MATERIALIZE_SUBFLOW_ACTIVITY,
    OPEN_RUN_DECISION_ACTIVITY,
    OPEN_RUN_FORM_ACTIVITY,
    RUN_TEMPLATE_WORKFLOW,
    CompleteRunDecision,
    CompleteRunForm,
    ExecuteActionInput,
    ExecuteActionResult,
    FinishTemplateRun,
    FormValue,
    LaunchFormSchema,
    MaterializeSubflow,
    OpenRunDecision,
    OpenRunForm,
    RunTemplateInput,
    RunTemplateResult,
    StepTrace,
    SubflowPin,
    TemplateRunRequest,
    TemplateRunStarted,
    action_pin,
    evaluate_graph_outputs,
    frozen_child_input,
)

# Jinja2 — детерминированный чистый Python: движок вычисляется в том же
# процессе, где исполняется воркфлоу. ``imports_passed_through`` объявляет
# пакет импортированным из хоста; подмодули, которые jinja2 подгружает лениво
# при первой компиляции, sandbox может переимпортировать и предупредить об этом
# (``Module ... was imported after initial workflow load``) — предупреждение
# не меняет результат, и выражения покрыты тестами на порядок узлов и песочницу.
with workflow.unsafe.imports_passed_through():
    import jinja2  # noqa: F401 — импорт объявляет пакет pass-through

    from urm_worker.expressions import ExpressionEngine

#: Повторы телеметрии (отчёт о запуске и шаге) безвредны — activity идемпотентны.
_RETRY_POLICY = RetryPolicy(maximum_attempts=3)
_REPORT_RETRY_POLICY = _RETRY_POLICY
MAX_GRAPH_STEPS = 1000

#: Повторы компенсации: ``undo`` идемпотентно по каноническому токену фазы
#: ``compensation`` (тот же узла ``node_id``, другая фаза), поэтому недоступный
#: плагин чинится повтором, а не теряет откат.
_COMPENSATION_RETRY_POLICY = RetryPolicy(maximum_attempts=3)

#: Потолок текста ошибки, который едет в ``run.error``: короткая сводка для
#: человека, а не дамп стека.
_MAX_ERROR_LEN = 1000
_CANCEL_MESSAGE = "прогон отменён сигналом cancel"


def _error_text(error: BaseException) -> str:
    """Текст ошибки для ``run.error`` — обрезанный и никогда не пустой."""
    text = str(error)[:_MAX_ERROR_LEN]
    return text if text else type(error).__name__


def _compensation_error_text(error: BaseException) -> str:
    """Причина неудавшегося undo, а не только ``Activity task failed``.

    Temporal оборачивает отказ activity в ``ActivityError``, чей ``str`` не несёт
    причину. Для компенсации важна именно она: ``CompensationUnavailable``
    означает отсутствие undo (эффект необратим), другой тип — ошибку самого undo.
    """
    cause = getattr(error, "cause", None)
    for _ in range(4):
        if cause is None:
            break
        if isinstance(cause, ApplicationError):
            return f"{cause.type}: {cause.message}" if cause.type else cause.message
        cause = getattr(cause, "cause", None)
    return _error_text(error)


def _run_report(  # noqa: PLR0913 — сигнатуру задаёт контракт отчёта
    request: RunTemplateInput,
    *,
    status: RunStatus,
    started_at: datetime,
    temporal_workflow_id: str,
    temporal_run_id: str,
    error: str | None = None,
) -> RunReport:
    """Отчёт о запуске: тип воркфлоу, шаблон и ревизия заявки, никогда dry-run.

    Планирование выполняется отдельно от Temporal workflow без вызова действий.
    """
    return RunReport(
        temporal_workflow_id=temporal_workflow_id,
        temporal_run_id=temporal_run_id,
        workflow_type=RUN_TEMPLATE_WORKFLOW,
        status=status,
        started_at=started_at,
        finished_at=None if status == "running" else workflow.now(),
        error=error,
        is_dry_run=False,
        template_name=request.template_name,
        template_revision=request.template_revision,
        template_run_request_id=request.id,
        schedule_id=request.schedule_id,
    )


async def _report_run(report: RunReport) -> None:
    """Отправить отчёт о запуске activity и пережить её неудачу.

    Отчёт — телеметрия: недоступный API не должен ронять прогон, который уже
    выполнил работу, поэтому ошибка логируется и глотается.
    """
    try:
        await workflow.execute_activity(
            REPORT_RUN_ACTIVITY,
            report,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_REPORT_RETRY_POLICY,
        )
    except CancelledError:
        raise
    except Exception:  # отчёт не влияет на результат прогона
        workflow.logger.warning("run reporting failed; the template run continues")


async def _finish_run(finish: FinishTemplateRun) -> None:
    """Зафиксировать исход заявки на запуск и пережить неудачу фиксации.

    Исход прогона уже уехал в ``/internal/runs``; фиксация заявки — та же
    телеметрия, что и отчёт: её недоступность не должна ронять прогон,
    который уже выполнил работу.
    """
    try:
        await workflow.execute_activity(
            FINISH_TEMPLATE_RUN_ACTIVITY,
            finish,
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_REPORT_RETRY_POLICY,
        )
    except CancelledError:
        raise
    except Exception:  # фиксация заявки не влияет на результат прогона
        workflow.logger.warning("template run finish reporting failed")


async def _execute_action(
    node: ActionNode,
    request: ExecuteActionInput,
    await_activity: Callable[[Awaitable[ExecuteActionResult]], Awaitable[ExecuteActionResult]],
) -> ExecuteActionResult:
    """Execute the action; its activity owns the canonical attempt journal."""
    inputs = request.inputs
    retry_policy = _action_retry_policy(node.retry, node_id=node.id)
    try:
        raw = await await_activity(
            workflow.start_activity(
                EXECUTE_ACTION_ACTIVITY,
                request,
                result_type=ExecuteActionResult,
                start_to_close_timeout=ACTIVITY_TIMEOUT,
                retry_policy=retry_policy,
                heartbeat_timeout=ACTION_HEARTBEAT_TIMEOUT,
                cancellation_type=ActivityCancellationType.WAIT_CANCELLATION_COMPLETED,
            )
        )
    except CancelledError:
        raise
    except Exception as error:
        text = _error_text(error)
        failure_trace = StepTrace(
            node_id=node.id, node_type=node.type, status="failed", detail=text, inputs=inputs
        )
        raise _StepFailedError(failure_trace, text) from error
    result = ExecuteActionResult.model_validate(raw)
    return result


class _StepFailedError(Exception):
    """Узел действия не выполнился после повторов.

    Несёт текст ошибки и уже собранную failed-трассу: ``run`` дописывает её к
    общей трассе, отчитывается о неудаче и возвращает терминальный результат.
    """

    def __init__(self, trace: StepTrace, error: str) -> None:
        super().__init__(error)
        self.trace = trace
        self.error = error


@dataclass(frozen=True)
class Advance:
    """Итог политики отказа: идти дальше, ``next_id`` ``None`` — конец ветки."""

    next_id: str | None


@dataclass(frozen=True)
class RetryCurrent:
    """Итог политики отказа: повторить тот же узел (``pause`` + ``resume``)."""


def _action_retry_policy(retry: RetrySpec | None, *, node_id: str) -> RetryPolicy:
    """Политика повторов узла: явный ``retry`` — из модели, иначе одна попытка.

    Без ``retry`` второй прогон упавшего шага молча сделал бы двойную работу:
    идемпотентность действия — обязанность плагина, а не догадка воркфлоу.
    ``backoff`` разбирается как ISO-8601-длительность или короткая запись
    (``10s``/``5m``/``1h``/``1d``); неразобранный ``backoff`` — ошибка узла, а
    не молча потерянная пауза.
    """
    if retry is None:
        return RetryPolicy(maximum_attempts=1)
    if retry.backoff is None:
        return RetryPolicy(maximum_attempts=retry.attempts)
    backoff = parse_delay(retry.backoff)
    if backoff is None:
        message = f"узел '{node_id}': retry.backoff '{retry.backoff}' не длительность"
        raise RuntimeError(message)
    return RetryPolicy(maximum_attempts=retry.attempts, initial_interval=backoff)


def _render_mapping(
    engine: ExpressionEngine,
    value: dict[str, Any],
    context: Mapping[str, object],
) -> dict[str, Any]:
    """Рекурсивно отрендерить словарь значений; не-словарь не ожидается, но
    проверка нужна mypy, который не выводит это из сигнатуры ``render``."""
    rendered = engine.render(value, context)
    return rendered if isinstance(rendered, dict) else {}


def _next_node_id(
    graph: Graph,
    node_id: str,
    engine: ExpressionEngine,
    context: Mapping[str, object],
) -> str | None:
    """Выбрать следующее ребро в порядке объявления.

    Первое ребро с истинным ``when`` выигрывает; ровно одно ребро без ``when`` —
    ветка по умолчанию, и она берётся только когда ни один предикат не совпал.
    ``None`` возвращается, когда узел не имеет исходящих рёбер или победившее
    ребро ведёт в ``null``: ветка завершена, а не потеряла выход.
    """
    outgoing = graph.outgoing(node_id)
    if not outgoing:
        return None
    default: Edge | None = None
    for edge in outgoing:
        if edge.when is None:
            if default is None:
                default = edge
            continue
        if engine.condition(edge.when, context):
            return edge.to
    if default is not None:
        return default.to
    raise RuntimeError(f"узел '{node_id}': ни одно when не истинно и нет ребра по умолчанию")


def _resolve_until(
    text: str,
    *,
    now: Callable[[], datetime] | None = None,
) -> datetime:
    """Превратить значение ``wait.until`` в момент: ISO-момент, длительность
    или число секунд. Неразобранное значение — отказ, а не молчаливый пропуск.

    ISO-момент без зоны (``2030-01-02`` или ``2030-01-02T09:00:00``) читается
    как UTC: ``workflow.now()`` всегда с зоной, а наивную дату вычитание
    отвергло бы ``TypeError`` вместо понятной ошибки. ``now`` подменяем, чтобы
    то же ядро исполнилось в dry-run без обращения к часам воркфлоу.
    """
    try:
        moment = datetime.fromisoformat(text)
    except ValueError:
        pass
    else:
        return moment if moment.tzinfo is not None else moment.replace(tzinfo=UTC)
    duration = parse_delay(text)
    if duration is not None:
        return (now or workflow.now)() + duration
    raise RuntimeError(f"узел wait: не разобрать момент {text!r}")


def _approval_timeout_seconds(node: ApprovalNode) -> float | None:
    """Preserve literal-duration precision for the API-owned deadline.

    The literal-duration parser is the same one ``wait`` and ``retry.backoff``
    use; an unparsed timeout is a node error, not an eternal wait.
    """
    if node.timeout is None:
        return None
    timeout = parse_delay(node.timeout)
    if timeout is None:
        message = f"узел approval '{node.id}': timeout '{node.timeout}' не длительность"
        raise RuntimeError(message)
    return timeout.total_seconds()


async def _advance_node(  # noqa: PLR0913 — сигнатуру задаёт контракт узла и подменяемые часы/сон
    node: ConditionNode | WaitNode | SetNode | SubflowNode,
    graph: Graph,
    engine: ExpressionEngine,
    context: dict[str, Any],
    *,
    now: Callable[[], datetime] | None = None,
    sleep: Callable[[timedelta], Awaitable[None] | None] | None = None,
) -> tuple[StepTrace, str | None]:
    """Обработать узел без вызова действия и вернуть трассу и следующий узел.

    ``action`` вынесен отдельно: у него есть отчёт о шаге, отдельная ветка
    падения и политика ``on_fail``. ``approval`` — тоже отдельно: он ждёт
    сигнал, а не просто идёт дальше. Здесь — condition, wait, set и subflow:
    они либо выбирают ветку, либо обновляют контекст, либо спят. Следующий узел
    ``None`` — ветка завершена (нет исходящего ребра или ребро ведёт в ``null``).

    Часы и сон подменяемы: боевой путь берёт ``workflow.now``/``workflow.sleep``,
    а dry-run передаёт свои, исполняя то же ядро без ожидания и обращений к
    часам воркфлоу. ``sleep`` возвращает awaitable, чтобы действительно ждать
    (боевой ``workflow.sleep``), или ``None``, чтобы не ждать (dry-run): у
    ожидания один потребитель — эта функция, а не второй путь ожидания. Трасса
    каждого узла несёт вычисленные входы: эта ветка — единственное место, где
    видны значения condition/wait/set/subflow.
    """
    clock = now or workflow.now
    sleeper = sleep or workflow.sleep
    if isinstance(node, ConditionNode):
        matched = _next_node_id(graph, node.id, engine, context)
        return (
            StepTrace(
                node_id=node.id,
                node_type=node.type,
                status="succeeded",
                detail=f"переход: {matched if matched is not None else 'завершение'}",
                inputs={"branch": matched},
            ),
            matched,
        )
    if isinstance(node, WaitNode):
        moment = _resolve_until(str(engine.render(node.until, context)), now=clock)
        delay = moment - clock()
        if delay > timedelta(0):
            blocking = sleeper(delay)
            if blocking is not None:
                await blocking
        return (
            StepTrace(
                node_id=node.id,
                node_type=node.type,
                status="succeeded",
                detail=f"ожидание до {moment.isoformat()}",
                inputs={"until": moment.isoformat()},
            ),
            _next_node_id(graph, node.id, engine, context),
        )
    if isinstance(node, SetNode):
        values = _render_mapping(engine, node.values, context)
        variables = context["vars"]
        if isinstance(variables, dict):
            variables.update(values)
        return (
            StepTrace(
                node_id=node.id,
                node_type=node.type,
                status="succeeded",
                detail=f"переменные: {', '.join(sorted(values))}",
                inputs=values,
            ),
            _next_node_id(graph, node.id, engine, context),
        )
    inputs = _render_mapping(engine, node.inputs, context)
    return (
        StepTrace(
            node_id=node.id,
            node_type=node.type,
            status="succeeded",
            detail=f"шаблон '{node.template}': входы {', '.join(sorted(inputs))}",
            inputs=inputs,
        ),
        _next_node_id(graph, node.id, engine, context),
    )


#: Один сделанный шаг, который понадобится для компенсации: узел, действие,
#: уже вычисленные входы, выходы прямого шага и номер визита.
_CompletedStep = tuple[str, str, dict[str, Any], dict[str, Any], int]


class _TerminalError(Exception):
    """Внутренний сигнал: прогон решил исход, ``run`` только фиксирует его.

    Несёт исход, трассу и текст ошибки. Так у прогона ровно одна точка
    терминального отчёта, а ветки ``on_fail``, ``approval`` и ``cancel`` лишь
    решают, какой исход наступил, — вместо возврата из середины обхода.
    """

    def __init__(
        self,
        status: Literal["succeeded", "failed", "canceled"],
        trace: list[StepTrace],
        error: str | None = None,
        *,
        already_terminal: bool = False,
        needs_compensation: bool = False,
    ) -> None:
        super().__init__(error or status)
        self.status = status
        self.trace = trace
        self.error = error
        self.already_terminal = already_terminal
        self.needs_compensation = needs_compensation


async def _compensate(
    completed: list[_CompletedStep],
    trace: list[StepTrace],
    request: RunTemplateInput,
) -> None:
    """Компенсировать сделанные шаги в обратном порядке.

    ``undo`` объявлен манифестом действия, поэтому вызов идёт activity
    ``urm.compensate-action``: воркфлоу сам плагины не резолвит. Тот же opaque
    ``node_id``, что у шага, но фаза ``compensation`` даёт отдельный
    канонический токен: повтор сигнала или рестарт в середине отката не делает
    работу дважды и не путается с действием. Сбой одной компенсации не отменяет
    остальные — он виден в трассе. Компенсируется ровно подтверждённый список
    ``completed``; действие без ``undo`` и неудавшееся ``undo`` остаются
    отдельными неуспехами, поэтому ``canceled`` не выдаёт себя за полный откат.

    Компенсация использует идентичность узла и отдельную фазу журнала.
    """
    for node_id, action_name, inputs, prior_outputs, occurrence in reversed(completed):
        try:
            action_request = ExecuteActionInput(
                node_id=node_id,
                occurrence=occurrence,
                action=action_name,
                inputs=inputs,
                phase="compensation",
                name=request.snapshot.graph.node(node_id).name,
                max_attempts=_COMPENSATION_RETRY_POLICY.maximum_attempts,
                pin=action_pin(request.snapshot.execution_manifest, action_name),
                prior_outputs=prior_outputs,
            )
            result = await workflow.execute_activity(
                COMPENSATE_ACTION_ACTIVITY,
                action_request,
                result_type=ExecuteActionResult,
                start_to_close_timeout=ACTIVITY_TIMEOUT,
                retry_policy=_COMPENSATION_RETRY_POLICY,
            )
            detail = f"компенсация {action_name}: {result.detail}"
            status: Literal["compensated", "failed"] = "compensated"
        except CancelledError:
            raise
        except Exception as error:  # сбой отката не скрывает остальные
            detail = f"компенсация {action_name} не удалась: {_compensation_error_text(error)}"
            status = "failed"
        trace.append(StepTrace(node_id=node_id, node_type="action", status=status, detail=detail))


async def _terminate(  # noqa: PLR0913 — сигнатуру задаёт контракт отчёта
    request: RunTemplateInput,
    *,
    status: Literal["succeeded", "failed", "canceled"],
    trace: list[StepTrace],
    started_at: datetime,
    info: workflow.Info,
    error: str | None = None,
    outputs: dict[str, FormValue] | None = None,
) -> RunTemplateResult:
    """Зафиксировать один терминальный исход прогона и заявки и вернуть его."""
    await _report_run(
        _run_report(
            request,
            status=status,
            started_at=started_at,
            temporal_workflow_id=info.workflow_id,
            temporal_run_id=info.run_id,
            error=error,
        )
    )
    await _finish_run(FinishTemplateRun(run_id=request.id, status=status, error=error))
    return RunTemplateResult(status=status, trace=trace, outputs=outputs or {}, error=error)


async def _finish_admission_failure(
    request: RunTemplateInput,
    *,
    started_at: datetime,
    info: workflow.Info,
) -> None:
    """Оставить терминальный след допуска, который не состоялся.

    Отчёт о запуске и завершение заявки — существующая best-effort телеметрия;
    здесь она лишь выполняется один раз до проброса явной ошибки допуска, чтобы
    сохранённая строка запуска получила попытку ``failed``, а принятая заявка не
    осталась запущенной. Успех не требуется: оба вызова глотают свои ошибки.
    """
    await _report_run(
        _run_report(
            request,
            status="failed",
            started_at=started_at,
            temporal_workflow_id=info.workflow_id,
            temporal_run_id=info.run_id,
            error="run admission unavailable",
        )
    )
    await _finish_run(
        FinishTemplateRun(run_id=request.id, status="failed", error="run admission unavailable")
    )


async def _mark_started(request: RunTemplateInput, info: workflow.Info) -> None:
    """Ребёнок отмечает собственную заявку запущенной; сбой — телеметрия.

    Верхнеуровневую заявку отмечает разбор непогашенных заявок. Материализованный
    ребёнок не проходит через него, поэтому фиксирует свой Temporal run сам —
    тем же endpoint'ом и тем же идентификатором, без выдуманных значений.
    """
    try:
        await workflow.execute_activity(
            MARK_TEMPLATE_RUN_STARTED_ACTIVITY,
            TemplateRunStarted(run_id=request.id, temporal_run_id=info.run_id),
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
    except CancelledError:
        raise
    except Exception:  # заявку всё равно можно погасить повтором разбора
        workflow.logger.warning("template run start reporting failed")


@dataclass
class _Walk:
    """Состояние обхода графа одного прогона.

    Несёт снимок, движок и контекст выражений, трассу шагов и сделанные для
    компенсации шаги. Обработчики узлов получают его целиком: у обхода один
    изменяемый предмет, а сигнатура обработчика не растёт с каждым новым полем.
    """

    request: RunTemplateInput
    graph: Graph
    engine: ExpressionEngine
    context: dict[str, Any]
    trace: list[StepTrace]
    completed: list[_CompletedStep]
    node_id: str
    run_id: str
    attempt_offsets: dict[str, int] = field(default_factory=dict)
    action_occurrences: dict[str, int] = field(default_factory=dict)
    #: Номер визита узла для durable-решения. Пересобирается реплеем
    #: детерминированно: каждый новый визит узла получает следующее число, а
    #: API делает ``(run, node, occurrence, kind)`` уникальным.
    decision_occurrences: dict[str, int] = field(default_factory=dict)
    #: Номер визита узла ``subflow``: тот же принцип, но ключ — материализация
    #: закреплённого ребёнка, поэтому повтор визита не переиспользует его.
    subflow_occurrences: dict[str, int] = field(default_factory=dict)
    compensate_on_exit: bool = True


def _validate_child_inputs(pin: SubflowPin, inputs: Mapping[str, Any]) -> dict[str, FormValue]:
    """Проверить входы ребёнка его замороженной схемой до материализации."""
    schema = LaunchFormSchema.model_validate(pin.inputs_schema)
    return schema.validate_variables(cast("Mapping[str, FormValue]", inputs))


def _validate_child_outputs(
    pin: SubflowPin, outputs: Mapping[str, FormValue]
) -> dict[str, FormValue]:
    """Проверить выходы ребёнка закреплённой схемой родителя."""
    schema = LaunchFormSchema.model_validate(pin.outputs_schema)
    return schema.validate_variables(outputs)


def _verify_child_pin(walk: _Walk, pin: SubflowPin, child: TemplateRunRequest) -> None:
    """Материализованный ребёнок обязан совпасть с закреплённым снимком.

    Ответ API не становится источником тела или манифеста: черновик каталога,
    изменившийся после публикации, не подменяет исполнение.
    """
    if child.dry_run:
        raise RuntimeError("материализованный подпроцесс не может быть dry-run")
    if child.template_name != pin.template_name or child.template_revision != pin.template_revision:
        raise RuntimeError("материализованный подпроцесс не совпадает с закреплённой идентичностью")
    if child.install_vars != walk.request.snapshot.install_vars:
        raise RuntimeError(
            "материализованный подпроцесс потерял закреплённые установочные переменные"
        )
    try:
        body_matches = Graph.model_validate(child.body) == pin.body
    except Exception:
        body_matches = False
    if not body_matches or child.execution_manifest != pin.execution_manifest:
        raise RuntimeError("материализованный подпроцесс разошёлся с закреплённым снимком")


def _child_result(raw: object) -> RunTemplateResult:
    return raw if isinstance(raw, RunTemplateResult) else RunTemplateResult.model_validate(raw)


@workflow.defn(name=RUN_TEMPLATE_WORKFLOW)
class RunTemplate:
    """Один настоящий прогон шаблона по графу.

    Трасса узлов и состояния шагов видны в истории запуска. Каждый упавший узел
    действия после исчерпания ретраев ведёт себя по ``on_fail``: ``fail`` —
    остановка без компенсации, ``rollback`` — ``undo`` сделанных шагов в
    обратном порядке и ``failed``, ``pause`` — durable-ожидание решения
    (resume/skip), ``continue`` — ошибка записана, обход продолжен. Узел
    ``approval`` открывает такое же ожидание approve/reject. Ожидание живёт в
    API: воркфлоу открывает его с номером визита узла, опрашивает
    детерминированным таймером и подтверждает потребление до перехода, поэтому
    рестарт воркера реплеит те же команды и то же решение. ``cancel`` в любой
    момент останавливает исполнение: только подтверждённые завершённые действия
    проходят попытку объявленного ``undo`` в обратном порядке, а успех или
    провал каждой попытки виден отдельно. Исход — ``canceled``, и он означает
    остановку, а не полный откат: необратимый эффект и неудавшееся ``undo`` не
    выдаются за отменённые. На падении воркфлоу не бросает исключение, а
    фиксирует исход и возвращается: прогон завершён, и его исход виден порталу,
    а не выглядит вечным ``running``.
    """

    def __init__(self) -> None:
        #: ``cancel`` — единственный сигнал управления прогоном; его состояние
        #: переживает рестарт вместе с историей.
        self._cancel_requested = False
        self._active_node: asyncio.Task[Any] | None = None
        self._active_node_cancel_sent = False
        self._form_hints: dict[str, int] = {}
        self._pending_form: str | None = None
        self._decision_hints: dict[str, int] = {}
        self._pending_decision: str | None = None
        self._branch_tasks: set[asyncio.Task[Any]] = set()

    @workflow.signal
    async def decision_changed(self, hint: dict[str, Any]) -> None:
        """A revision is a wakeup hint, never a decision outcome."""
        if set(hint) != {"wait_id", "revision"}:
            return
        wait_id, revision = hint["wait_id"], hint["revision"]
        if (
            not isinstance(wait_id, str)
            or type(revision) is not int
            or revision < 1
            or (self._pending_decision is not None and wait_id != self._pending_decision)
        ):
            return
        self._decision_hints[wait_id] = max(self._decision_hints.get(wait_id, 0), revision)

    @workflow.signal
    async def form_changed(self, hint: dict[str, Any]) -> None:
        """A revision is a wakeup hint, never an answer or a success decision."""
        if set(hint) != {"wait_id", "revision"}:
            return
        wait_id, revision = hint["wait_id"], hint["revision"]
        if (
            not isinstance(wait_id, str)
            or type(revision) is not int
            or revision < 1
            or (self._pending_form is not None and wait_id != self._pending_form)
        ):
            return
        self._form_hints[wait_id] = max(self._form_hints.get(wait_id, 0), revision)

    @workflow.signal
    async def cancel(self) -> None:
        """Отменить прогон: компенсировать сделанное как ``rollback``."""
        self._cancel_requested = True
        if (
            self._active_node is not None
            and not self._active_node.done()
            and not self._active_node_cancel_sent
        ):
            # The SDK uncancels the task while waiting for activity cleanup.
            # A repeated signal must not interrupt that wait a second time.
            self._active_node_cancel_sent = True
            self._active_node.cancel()
        # No await in this loop: the set cannot change while it is iterated.
        for task in self._branch_tasks:
            if not task.done():
                task.cancel()

    async def _pause(self, node: ActionNode, walk: _Walk) -> str:
        """Дождаться durable-решения о приостановленном прогоне.

        Возвращает ``resume``/``skip``/``cancel``. Решение и его действие читает
        API; ``cancel`` (сигнал или отмена прогона в API) отменяет ожидание, и
        компенсацией владеет обработчик политики отказа.
        """
        state = await self._open_decision(
            walk, node_id=node.id, kind="pause", assignees="", timeout_seconds=None
        )
        state = await self._await_decision(state)
        if self._cancel_requested or state["status"] == "canceled":
            self._cancel_requested = False
            return "cancel"
        if state["status"] == "expired":
            message = f"узел '{node.id}': ожидание решения истекло"
            walk.trace.append(
                StepTrace(node_id=node.id, node_type=node.type, status="failed", detail=message)
            )
            raise _TerminalError("failed", walk.trace, message)
        if state["action"] == "resume":
            return "resume"
        if state["action"] == "skip":
            return "skip"
        message = f"узел '{node.id}': ожидание решения без действия resume/skip"
        raise RuntimeError(message)

    async def _open_decision(
        self,
        walk: _Walk,
        *,
        node_id: str,
        kind: Literal["approval", "pause"],
        assignees: str,
        timeout_seconds: float | None,
    ) -> dict[str, Any]:
        """Открыть durable-ожидание с номером визита узла.

        Номер визита — счётчик в состоянии воркфлоу: реплей пересобирает его из
        истории теми же шагами, а API делает ``(run, node, occurrence, kind)``
        уникальным, поэтому повторная доставка open возвращает то же ожидание, а
        другой визит узла не может потребить чужое решение.

        ``run_id`` в ответе — UUID запуска API, а путь адресован Temporal
        execution ID: это разные идентификаторы, поэтому ожидание сверяется по
        своему ``wait_id`` и провенансу node/occurrence/kind, а не равенством
        двух run id.
        """
        occurrence = walk.decision_occurrences.get(node_id, 0) + 1
        walk.decision_occurrences[node_id] = occurrence
        state: dict[str, Any] = await workflow.execute_activity(
            OPEN_RUN_DECISION_ACTIVITY,
            OpenRunDecision(
                run_id=walk.run_id,
                node_id=node_id,
                occurrence=occurrence,
                kind=kind,
                assignees=assignees,
                timeout_seconds=timeout_seconds,
            ),
            result_type=dict[str, Any],
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        expected = {"node_id": node_id, "occurrence": occurrence, "kind": kind}
        if any(state.get(key) != value for key, value in expected.items()):
            message = f"узел '{node_id}': API вернул чужое ожидание решения"
            raise RuntimeError(message)
        wait_id = state.get("wait_id")
        if not isinstance(wait_id, str) or not wait_id:
            message = f"узел '{node_id}': ожидание решения без wait_id"
            raise RuntimeError(message)
        return state

    @staticmethod
    def _decision_provenance(state: dict[str, Any]) -> tuple[object, object, object]:
        """Провенанс ожидания, не зависящий от run UUID API."""
        return state.get("node_id"), state.get("occurrence"), state.get("kind")

    @classmethod
    def _verify_decision(
        cls, state: dict[str, Any], wait_id: str, provenance: tuple[object, object, object]
    ) -> None:
        """Прочитанное или подтверждённое состояние принадлежит тому же ожиданию."""
        if state.get("wait_id") != wait_id or cls._decision_provenance(state) != provenance:
            message = f"ожидание решения '{wait_id}': API вернул другое ожидание"
            raise RuntimeError(message)

    @staticmethod
    def _decision_wait_timeout(state: dict[str, Any]) -> timedelta:
        """Compute bounded fallback wait respecting any API decision deadline."""
        deadline_raw = state.get("deadline_at") or state.get("expires_at")
        if not isinstance(deadline_raw, str):
            return DECISION_SIGNAL_FALLBACK_INTERVAL
        with suppress(ValueError):
            deadline = datetime.fromisoformat(deadline_raw)
            if deadline.tzinfo is None:
                deadline = deadline.replace(tzinfo=UTC)
            remaining = deadline - workflow.now()
            if remaining <= timedelta(seconds=1):
                return timedelta(seconds=1)
            return min(remaining, DECISION_SIGNAL_FALLBACK_INTERVAL)
        return DECISION_SIGNAL_FALLBACK_INTERVAL

    async def _wait_for_decision_wake(
        self,
        wait_id: str,
        observed_hint: int,
        state: dict[str, Any],
        *,
        signal_aware: bool,
    ) -> dict[str, Any]:
        """Sleep up to fallback timeout or wakeup signal, then refresh API state."""
        with suppress(TimeoutError):
            if signal_aware:

                def _decision_woken(observed: int = observed_hint) -> bool:
                    return self._cancel_requested or self._decision_hints.get(wait_id, 0) > observed

                await workflow.wait_condition(
                    _decision_woken,
                    timeout=self._decision_wait_timeout(state),
                )
            else:
                # The timer only wakes the authoritative read below.
                await workflow.wait_condition(
                    lambda: self._cancel_requested, timeout=DECISION_POLL_INTERVAL
                )
        if self._cancel_requested:
            return state
        return await self._fetch_decision(wait_id)

    async def _await_decision(self, state: dict[str, Any]) -> dict[str, Any]:
        """Довести ожидание до терминального состояния.

        Возвращает состояние ``completed`` (действие потреблено), ``canceled``
        (сигнал или отмена прогона) либо ``expired`` (дедлайн API). ``waiting`` и
        ``decided`` не возвращаются: решение читается у API, сигнал
        ``decision_changed`` будит ожидание сразу, а таймер служит страховкой.
        """
        wait_id: str = state["wait_id"]
        provenance = self._decision_provenance(state)
        signal_aware = workflow.patched("urm-decision-signal-v1")
        observed_hint = 0
        if signal_aware:
            self._pending_decision = wait_id
            self._decision_hints = {wait_id: self._decision_hints.get(wait_id, 0)}
            revision = state.get("revision")
            observed_hint = revision if isinstance(revision, int) else 0
        try:
            while True:
                if self._cancel_requested:
                    return await self._abandon_decision(state)
                status = state["status"]
                if status in {"decided", "completed"}:
                    state = await self._complete_decision(state)
                    self._verify_decision(state, wait_id, provenance)
                    if state["status"] in {"completed", "canceled", "expired"}:
                        return state
                elif status in {"canceled", "expired"}:
                    return state
                elif status != "waiting":
                    message = f"ожидание решения '{wait_id}': состояние {status!r}"
                    raise RuntimeError(message)
                state = await self._wait_for_decision_wake(
                    wait_id, observed_hint, state, signal_aware=signal_aware
                )
                self._verify_decision(state, wait_id, provenance)
                rev = state.get("revision")
                if signal_aware and isinstance(rev, int):
                    observed_hint = max(observed_hint, rev)
        finally:
            if signal_aware:
                self._pending_decision = None
                self._decision_hints.pop(wait_id, None)

    async def _complete_decision(self, state: dict[str, Any]) -> dict[str, Any]:
        """Подтвердить потребление решения; повтор возвращает сохранённый итог.

        Действие, прочитанное как ``decided``, не может подмениться подтверждением:
        расхождение — протокольная ошибка, а не второе решение.
        """
        decided_action = state["action"] if state["status"] == "decided" else None
        if state["status"] == "decided" and decided_action is None:
            message = f"ожидание решения '{state['wait_id']}': решение без действия"
            raise RuntimeError(message)
        completed: dict[str, Any] = await workflow.execute_activity(
            COMPLETE_RUN_DECISION_ACTIVITY,
            CompleteRunDecision(
                wait_id=state["wait_id"], revision=state["revision"], outcome="consumed"
            ),
            result_type=dict[str, Any],
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        if (
            decided_action is not None
            and completed.get("status") == "completed"
            and completed.get("action") != decided_action
        ):
            message = f"ожидание решения '{state['wait_id']}': API вернул другое действие"
            raise RuntimeError(message)
        return completed

    async def _abandon_decision(self, state: dict[str, Any]) -> dict[str, Any]:
        """Отменить ожидание; отмена уже владеет компенсацией.

        Недоступность или чужой ответ подтверждения не отменяет компенсацию:
        intent отмены остаётся в API, а прогон всё равно фиксирует ``canceled``.
        """
        if state["status"] not in {"waiting", "decided"}:
            return {**state, "status": "canceled", "action": None}
        try:
            canceled: dict[str, Any] = await workflow.execute_activity(
                COMPLETE_RUN_DECISION_ACTIVITY,
                CompleteRunDecision(
                    wait_id=state["wait_id"], revision=state["revision"], outcome="canceled"
                ),
                result_type=dict[str, Any],
                start_to_close_timeout=ACTIVITY_TIMEOUT,
                retry_policy=_RETRY_POLICY,
            )
        except ActivityError:
            workflow.logger.warning("decision cancellation acknowledgement failed")
            return {**state, "status": "canceled", "action": None}
        if canceled.get("wait_id") != state["wait_id"]:
            workflow.logger.warning("decision cancellation acknowledgement identity mismatch")
            return {**state, "status": "canceled", "action": None}
        return canceled

    async def _fetch_decision(self, wait_id: str) -> dict[str, Any]:
        state: dict[str, Any] = await workflow.execute_activity(
            GET_RUN_DECISION_ACTIVITY,
            wait_id,
            result_type=dict[str, Any],
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        return state

    @workflow.run
    async def run(self, request: RunTemplateInput) -> RunTemplateResult:
        """Исполнить граф: начать отчёт, обойти узлы, зафиксировать исход.

        Обход разложен на обработчики узлов (``_walk_node`` и его ветки):
        когнитивная сложность одного метода ниже порога Sonar, а порядок
        Temporal-команд — отчёт, activity, ``wait_condition``/``sleep``,
        компенсация — остаётся тем же, поэтому история реплеится без
        расхождений.
        """
        started_at = workflow.now()
        info = workflow.info()
        # Допуск обязателен: шаги графа открывают журнал по строке ``run``,
        # которую создаёт этот отчёт. Терминальные отчёты — телеметрия.
        admission = _run_report(
            request,
            status="running",
            started_at=started_at,
            temporal_workflow_id=info.workflow_id,
            temporal_run_id=info.run_id,
        )
        try:
            await admit_run(admission, timeout=ACTIVITY_TIMEOUT)
        except ApplicationError as error:
            if error.type != ADMISSION_UNAVAILABLE:
                raise
            # Прогон не начат, но принятая заявка не имеет права остаться
            # запущенной, а строка запуска могла уже сохраниться (отчёт
            # закоммичен, подтверждение потеряно). Терминальная бухгалтерия —
            # та же best-effort телеметрия, что и ниже: её сбой не скрывает
            # причину отказа.
            await _finish_admission_failure(request, started_at=started_at, info=info)
            raise
        if request.parent_request_id is not None:
            await _mark_started(request, info)

        engine = ExpressionEngine(salt=request.id)
        variables = dict(request.snapshot.install_vars)
        context: dict[str, Any] = {
            "vars": variables,
            "form": dict(request.variables),
            "steps": {},
            "run": {"id": request.id, "now": workflow.now().isoformat()},
        }
        walk = _Walk(
            request=request,
            graph=request.snapshot.graph,
            engine=engine,
            context=context,
            trace=[],
            completed=[],
            node_id=request.snapshot.graph.start,
            run_id=info.run_id,
        )
        # Ошибка выражения вне узла действия (например, неизвестная переменная
        # в условии) не должна оставлять прогон в вечном ``running``: она
        # завершает его терминальным ``failed``, как и падение действия.
        try:
            steps_executed = 0
            while True:
                if steps_executed >= MAX_GRAPH_STEPS:
                    raise RuntimeError(f"превышен предел шагов графа ({MAX_GRAPH_STEPS})")
                steps_executed += 1
                if not await self._walk_node(walk):
                    break
        except _TerminalError as terminal:
            if terminal.already_terminal:
                return RunTemplateResult(status=terminal.status, trace=terminal.trace)
            return await _terminate(
                request,
                status=terminal.status,
                trace=terminal.trace,
                started_at=started_at,
                info=info,
                error=terminal.error,
            )
        except CancelledError:
            raise
        except Exception as error:  # ошибка выражения завершает прогон, а не висит
            failure_text = f"узел '{walk.node_id}' завершился ошибкой: {_error_text(error)}"
            walk.trace.append(
                StepTrace(
                    node_id=walk.node_id,
                    node_type=walk.graph.node(walk.node_id).type,
                    status="failed",
                    detail=_error_text(error),
                )
            )
            return await _terminate(
                request,
                status="failed",
                trace=walk.trace,
                started_at=started_at,
                info=info,
                error=failure_text,
            )

        # У последнего узла нет следующей итерации, где ``cancel`` проверяется
        # до узла: сигнал, пришедший во время него, обязан отменить прогон и
        # компенсировать сделанное, а не завершиться успехом.
        if self._cancel_requested:
            self._cancel_requested = False
            await _compensate(walk.completed, walk.trace, walk.request)
            return await _terminate(
                request,
                status="canceled",
                trace=walk.trace,
                started_at=started_at,
                info=info,
                error=_CANCEL_MESSAGE,
            )

        try:
            outputs = evaluate_graph_outputs(walk.graph, walk.engine, walk.context)
        except Exception as error:
            failure_text = f"выходы процесса не вычислены: {_error_text(error)}"
            return await _terminate(
                request,
                status="failed",
                trace=walk.trace,
                started_at=started_at,
                info=info,
                error=failure_text,
            )

        return await _terminate(
            request,
            status="succeeded",
            trace=walk.trace,
            started_at=started_at,
            info=info,
            outputs=outputs,
        )

    async def _walk_node(self, walk: _Walk) -> bool:
        """Обработать текущий узел; ``False`` — ветка завершена.

        Точка ветвления по типу узла: тело каждого типа вынесено в свой метод,
        чтобы решение не росло с числом типов. ``cancel`` проверяется до узла —
        сигнал отменяет прогон в любой момент, компенсируя сделанное.
        """
        if self._cancel_requested:
            await self._cancel_walk(walk)
        node = walk.graph.node(walk.node_id)
        next_node: str | None
        if isinstance(node, ParallelNode):
            next_node = await self._parallel_node(node, walk)
        elif isinstance(node, JoinNode):
            walk.trace.append(
                StepTrace(
                    node_id=node.id,
                    node_type=node.type,
                    status="succeeded",
                    detail="параллельные ветки сошлись",
                )
            )
            next_node = _next_node_id(walk.graph, node.id, walk.engine, walk.context)
        elif isinstance(node, ApprovalNode):
            next_node = await self._approval_node(node, walk)
        elif isinstance(node, ActionNode):
            next_node = await self._action_node(node, walk)
        elif isinstance(node, FormNode):
            next_node = await self._form_node(node, walk)
        elif isinstance(node, SubflowNode):
            next_node = await self._subflow_node(node, walk)
        else:
            try:
                step_trace, next_node = await self._await_node(
                    _advance_node(node, walk.graph, walk.engine, walk.context, sleep=workflow.sleep)
                )
            except asyncio.CancelledError:
                if not self._cancel_requested:
                    raise
                await self._cancel_walk(walk)
            walk.trace.append(step_trace)
        return self._advance(walk, next_node)

    @staticmethod
    def _advance(walk: _Walk, next_node: str | None) -> bool:
        """Перейти к следующему узлу; ``False`` — достигнут конец ветки."""
        if next_node is None:
            return False
        walk.node_id = next_node
        return True

    async def _await_node[T](self, operation: Awaitable[T]) -> T:
        task = asyncio.ensure_future(operation)
        self._active_node = task
        self._active_node_cancel_sent = False
        try:
            return await task
        finally:
            self._active_node = None

    async def _cancel_walk(self, walk: _Walk, detail: str = _CANCEL_MESSAGE) -> NoReturn:
        self._cancel_requested = False
        if walk.compensate_on_exit:
            await _compensate(walk.completed, walk.trace, walk.request)
        raise _TerminalError(
            "canceled", walk.trace, detail, needs_compensation=not walk.compensate_on_exit
        )

    async def _parallel_node(self, node: ParallelNode, walk: _Walk) -> str | None:
        """Выполнить исходящие ветки ``parallel`` конкурентно и объединить состояние у ``join``."""
        branches = walk.graph.outgoing(node.id)
        walk.trace.append(
            StepTrace(
                node_id=node.id,
                node_type=node.type,
                status="succeeded",
                detail=f"разветвление: {len(branches)} ветки",
            )
        )
        branch_walks: list[_Walk] = []
        tasks: list[asyncio.Task[str | None]] = []
        for edge in branches:
            assert edge.to is not None
            child_walk = _Walk(
                request=walk.request,
                graph=walk.graph,
                engine=walk.engine,
                context=copy.deepcopy(walk.context),
                trace=[],
                completed=[],
                node_id=edge.to,
                run_id=walk.run_id,
                attempt_offsets=dict(walk.attempt_offsets),
                action_occurrences=dict(walk.action_occurrences),
                decision_occurrences=dict(walk.decision_occurrences),
                subflow_occurrences=dict(walk.subflow_occurrences),
                compensate_on_exit=False,
            )
            branch_walks.append(child_walk)
            task = asyncio.create_task(self._run_parallel_branch(child_walk))
            tasks.append(task)
            self._branch_tasks.add(task)

        try:
            joins = await self._gather_branches(tasks, branch_walks, walk)
        finally:
            for task in tasks:
                self._branch_tasks.discard(task)

        self._merge_branch_walks(walk, branch_walks)
        join_targets = {target for target in joins if target is not None}
        if not join_targets:
            return None
        if len(join_targets) > 1:
            raise RuntimeError(f"parallel '{node.id}': ветки сошлись в разных join")
        return next(iter(join_targets))

    async def _run_parallel_branch(self, walk: _Walk) -> str | None:
        steps_executed = 0
        while True:
            if steps_executed >= MAX_GRAPH_STEPS:
                raise RuntimeError(f"превышен предел шагов графа ({MAX_GRAPH_STEPS})")
            steps_executed += 1
            current = walk.graph.node(walk.node_id)
            if isinstance(current, JoinNode):
                return current.id
            if not await self._walk_node(walk):
                return None

    async def _gather_branches(
        self,
        tasks: list[asyncio.Task[str | None]],
        branch_walks: list[_Walk],
        parent_walk: _Walk,
    ) -> list[str | None]:
        pending = list(tasks)
        first_error: BaseException | None = None
        while pending:
            done, pending = await workflow.wait(pending, return_when=asyncio.FIRST_EXCEPTION)
            for finished in done:
                exc = finished.exception()
                if exc is not None and first_error is None:
                    first_error = exc
            if first_error is not None and pending:
                for task in pending:
                    task.cancel()
                await asyncio.gather(*pending, return_exceptions=True)
                break
        if first_error is not None:
            self._merge_branch_walks(parent_walk, branch_walks)
            if isinstance(first_error, _TerminalError):
                if first_error.needs_compensation:
                    await _compensate(parent_walk.completed, parent_walk.trace, parent_walk.request)
                raise _TerminalError(
                    first_error.status,
                    parent_walk.trace,
                    first_error.error,
                    already_terminal=first_error.already_terminal,
                ) from first_error
            if isinstance(first_error, CancelledError):
                raise first_error
            raise first_error
        return [task.result() for task in tasks]

    @staticmethod
    def _merge_branch_walks(parent: _Walk, children: list[_Walk]) -> None:
        parent_vars = parent.context.get("vars")
        parent_steps = parent.context.get("steps")
        for child in children:
            parent.trace.extend(child.trace)
            parent.completed.extend(child.completed)
            child_vars = child.context.get("vars")
            if isinstance(parent_vars, dict) and isinstance(child_vars, dict):
                parent_vars.update(child_vars)
            child_steps = child.context.get("steps")
            if isinstance(parent_steps, dict) and isinstance(child_steps, dict):
                parent_steps.update(child_steps)
            for key, count in child.action_occurrences.items():
                parent.action_occurrences[key] = max(parent.action_occurrences.get(key, 0), count)
            for key, count in child.attempt_offsets.items():
                parent.attempt_offsets[key] = max(parent.attempt_offsets.get(key, 0), count)
            for key, count in child.decision_occurrences.items():
                parent.decision_occurrences[key] = max(
                    parent.decision_occurrences.get(key, 0), count
                )
            for key, count in child.subflow_occurrences.items():
                parent.subflow_occurrences[key] = max(parent.subflow_occurrences.get(key, 0), count)

    async def _form_node(self, node: FormNode, walk: _Walk) -> str | None:
        """Wait durably; only authoritative API completion unlocks the next edge.

        API open/complete/reconcile own the form journal attempt. No ordinary
        step close or terminal write follows an API-terminalized outcome.
        """
        state: dict[str, Any] = await workflow.execute_activity(
            OPEN_RUN_FORM_ACTIVITY,
            OpenRunForm(
                run_id=walk.run_id,
                node_id=node.id,
                name=node.name or node.id,
                initial_values=_render_mapping(walk.engine, node.prefill, walk.context),
            ),
            result_type=dict[str, Any],
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        wait_id: str = state["wait_id"]
        self._pending_form = wait_id
        self._form_hints = {wait_id: self._form_hints.get(wait_id, 0)}
        try:
            return await self._run_pending_form(node, walk, state)
        finally:
            self._pending_form = None
            self._form_hints.pop(wait_id, None)

    async def _run_pending_form(
        self, node: FormNode, walk: _Walk, state: dict[str, Any]
    ) -> str | None:
        """Consume authoritative revisions while hints only wake the wait."""
        wait_id: str = state["wait_id"]
        observed_hint: int = state["revision"]
        completed_authority: tuple[str, int, str, str | None] | None = None

        def changed() -> bool:
            return self._cancel_requested or self._form_hints.get(wait_id, 0) > observed_hint

        while True:
            if state["status"] == "cleared" and state["outcome"] == "rejected":
                state = await self._fetch_form_successor(state)
                wait_id = state["wait_id"]
                self._pending_form = wait_id
                self._form_hints = {wait_id: self._form_hints.get(wait_id, 0)}
                observed_hint = state["revision"]
                continue
            terminal_result = await self._form_terminal_result(node, state, walk)
            if terminal_result is not None:
                return terminal_result.next_id
            if state["status"] == "submitted":
                state, completed_authority, progressed = await self._complete_pending_candidate(
                    state, node, walk, completed_authority
                )
                if progressed:
                    continue
                # A conflict readback is authority, not progress. Consume this
                # revision and wait for a newer hint (deadline/cancel included)
                # instead of re-running providers against the same candidate.
                observed_hint = max(observed_hint, state["revision"])
            await workflow.wait_condition(changed)
            if self._cancel_requested:
                continue
            state, observed_hint = await self._refresh_pending_form(wait_id, state, observed_hint)

    @staticmethod
    def _form_authority(state: dict[str, Any]) -> tuple[str, int, str, str | None]:
        return state["wait_id"], state["revision"], state["status"], state["outcome"]

    async def _complete_pending_candidate(
        self,
        state: dict[str, Any],
        node: FormNode,
        walk: _Walk,
        completed_authority: tuple[str, int, str, str | None] | None,
    ) -> tuple[dict[str, Any], tuple[str, int, str, str | None], bool]:
        authority = self._form_authority(state)
        if authority == completed_authority:
            return state, authority, False
        state = await self._complete_form(state, node, walk)
        return state, authority, self._form_authority(state) != authority

    async def _fetch_form_successor(self, state: dict[str, Any]) -> dict[str, Any]:
        successor = state.get("successor_id")
        if not isinstance(successor, str) or successor == state["wait_id"]:
            raise ValueError("rejected form has no recorded successor")
        self._pending_form = successor
        self._form_hints = {successor: self._form_hints.get(successor, 0)}
        return await self._fetch_form(successor)

    async def _refresh_pending_form(
        self, wait_id: str, state: dict[str, Any], observed_hint: int
    ) -> tuple[dict[str, Any], int]:
        fetched_hint = self._form_hints.get(wait_id, 0)
        try:
            refreshed = await self._fetch_form(wait_id)
        except ActivityError:
            if not self._cancel_requested:
                raise
            # A cancel signal arriving during GET still owns compensation.
            return state, observed_hint
        # A later signal during activity/replay must not be swallowed.
        return refreshed, max(observed_hint, refreshed["revision"], fetched_hint)

    async def _form_terminal_result(
        self, node: FormNode, state: dict[str, Any], walk: _Walk
    ) -> Advance | None:
        """Preserve API-terminal outcome priority over cancellation and completion.

        ``None`` means the form is still pending; ``Advance(next_id)`` means the
        form reached a terminal outcome, where ``next_id`` ``None`` ends the branch.
        """
        if state["status"] == "cleared" and state["outcome"] in {
            "timeout",
            "authorization_denied",
        }:
            return self._completed_form(node, state, walk)
        if self._cancel_requested:
            return await self._cancel_form(node, state, walk)
        if state["status"] != "cleared":
            return None
        if state["outcome"] == "run_terminal":
            # run_terminal can mean persisted cancellation intent, not a terminal
            # run. Read authority; describe/signal failures cannot disable compensation.
            cancel_pending = await self._form_cancel_pending(walk.run_id)
            if cancel_pending or self._cancel_requested:
                return await self._cancel_form(node, state, walk)
        return self._completed_form(node, state, walk)

    async def _complete_form(
        self, state: dict[str, Any], node: FormNode, walk: _Walk
    ) -> dict[str, Any]:
        try:
            completed: dict[str, Any] = await workflow.execute_activity(
                COMPLETE_RUN_FORM_ACTIVITY,
                CompleteRunForm(
                    wait_id=state["wait_id"],
                    revision=state["revision"],
                    node=node,
                    manifest=walk.request.snapshot.execution_manifest,
                    context=walk.context,
                    expression_salt=walk.request.id,
                ),
                result_type=dict[str, Any],
                start_to_close_timeout=ACTIVITY_TIMEOUT,
                retry_policy=_RETRY_POLICY,
            )
            return completed
        except ActivityError:
            if not self._cancel_requested:
                raise
            # Cancellation can revoke retry/ref delivery; discard answers and
            # enter the existing compensation path on the next iteration.
            return state

    async def _form_cancel_pending(self, run_id: str) -> bool:
        """Missing authority is recoverable, never proof of terminal success/failure."""
        while True:
            try:
                pending: bool = await workflow.execute_activity(
                    CHECK_RUN_CANCEL_REQUEST_ACTIVITY,
                    run_id,
                    result_type=bool,
                    start_to_close_timeout=ACTIVITY_TIMEOUT,
                    retry_policy=_RETRY_POLICY,
                )
                return pending
            except ActivityError:
                if self._cancel_requested:
                    return True
                workflow.logger.warning("form cancellation authority unavailable; retrying")
                try:
                    await workflow.wait_condition(
                        lambda: self._cancel_requested,
                        timeout=timedelta(seconds=5),
                    )
                except TimeoutError:
                    continue
                return True

    async def _cancel_form(self, node: FormNode, state: dict[str, Any], walk: _Walk) -> Advance:
        """Fence answers, then use the existing compensation/canceled path."""
        if state["status"] != "cleared":
            try:
                state = await self._fetch_form(state["wait_id"])
            except ActivityError:
                # Cancel intent already fences API answers; an unavailable
                # refresh must not disable compensation.
                workflow.logger.warning("form cancellation refresh failed")
            if state["outcome"] in {"timeout", "authorization_denied"}:
                return self._completed_form(node, state, walk)
        self._cancel_requested = False
        if walk.compensate_on_exit:
            await _compensate(walk.completed, walk.trace, walk.request)
        walk.trace.append(
            StepTrace(
                node_id=node.id,
                node_type=node.type,
                status="failed",
                detail="run_terminal",
                name=node.name,
            )
        )
        raise _TerminalError(
            "canceled",
            walk.trace,
            _CANCEL_MESSAGE,
            needs_compensation=not walk.compensate_on_exit,
        )

    async def _fetch_form(self, wait_id: str) -> dict[str, Any]:
        state: dict[str, Any] = await workflow.execute_activity(
            GET_RUN_FORM_ACTIVITY,
            wait_id,
            result_type=dict[str, Any],
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        return state

    def _completed_form(self, node: FormNode, state: dict[str, Any], walk: _Walk) -> Advance:
        outcome = state["outcome"]
        if outcome != "completed":
            walk.trace.append(
                StepTrace(
                    node_id=node.id,
                    node_type=node.type,
                    status="failed",
                    name=node.name,
                    detail=outcome,
                )
            )
            raise _TerminalError("failed", walk.trace, outcome, already_terminal=True)
        outputs = state["values"] or {}
        walk.context["steps"][node.id] = {"output": dict(outputs)}
        walk.trace.append(
            StepTrace(
                node_id=node.id,
                node_type=node.type,
                status="succeeded",
                name=node.name,
                detail="completed",
                outputs=outputs,
            )
        )
        return Advance(_next_node_id(walk.graph, node.id, walk.engine, walk.context))

    async def _subflow_node(self, node: SubflowNode, walk: _Walk) -> str | None:
        """Исполнить закреплённого ребёнка и вернуть следующий узел.

        Ребёнок материализуется API из замороженного пина, стартует как
        отдельный ``RunTemplate`` с детерминированным id и владеет собственной
        заявкой и прогоном. Родитель ждёт его результат, публикует шаг в журнал
        и отдаёт типизированные выходы в ``steps``.
        """
        pin = walk.request.snapshot.execution_manifest.subflows.get(node.id)
        if pin is None:
            message = f"узел '{node.id}': закреплённый подпроцесс не найден"
            raise RuntimeError(message)
        inputs = _render_mapping(walk.engine, node.inputs, walk.context)
        occurrence = walk.subflow_occurrences.get(node.id, 0) + 1
        walk.subflow_occurrences[node.id] = occurrence
        started_at = workflow.now()
        await self._report_subflow_step(
            walk,
            node,
            status="running",
            started_at=started_at,
            detail=f"подпроцесс {pin.template_name}@{pin.template_revision}",
        )
        variables = _validate_child_inputs(pin, inputs)
        try:
            child = await self._materialize_child(walk, node, pin, occurrence, variables)
        except ActivityError:
            if not self._cancel_requested:
                raise
            await self._cancel_walk(walk)
        if self._cancel_requested:
            await self._abandon_unstarted_child(node, pin, walk, child.id, started_at)
        child_input = frozen_child_input(
            pin,
            request_id=child.id,
            variables=child.variables,
            install_vars=child.install_vars,
            parent_request_id=walk.request.id,
        )
        child_result, parent_canceled = await self._run_child(child.id, child_input)
        if child_result.status == "succeeded":
            return await self._accept_child_success(
                node,
                pin,
                walk,
                child_id=child.id,
                inputs=inputs,
                started_at=started_at,
                child_result=child_result,
            )
        if parent_canceled:
            await self._report_subflow_step(
                walk,
                node,
                status="failed",
                started_at=started_at,
                detail=f"подпроцесс {pin.template_name}@{pin.template_revision}; "
                f"ребёнок {child.id}: отменён",
            )
            await self._cancel_walk(walk)
        if child_result.status == "canceled":
            await self._report_subflow_step(
                walk,
                node,
                status="failed",
                started_at=started_at,
                detail=f"подпроцесс {pin.template_name}@{pin.template_revision}; "
                f"ребёнок {child.id}: отменён",
            )
            await self._cancel_walk(walk, f"узел '{node.id}': подпроцесс отменён")
        detail = (
            f"подпроцесс {pin.template_name}@{pin.template_revision}; ребёнок {child.id}: failed"
        )
        if child_result.error:
            detail = f"{detail}: {child_result.error}"
        walk.trace.append(
            StepTrace(
                node_id=node.id,
                node_type=node.type,
                status="failed",
                detail=detail,
                inputs=inputs,
            )
        )
        await self._report_subflow_step(
            walk, node, status="failed", started_at=started_at, detail=detail
        )
        raise _TerminalError("failed", walk.trace, f"узел '{node.id}': {detail}")

    async def _accept_child_success(  # noqa: PLR0913 — контракт узла и журнального шага
        self,
        node: SubflowNode,
        pin: SubflowPin,
        walk: _Walk,
        *,
        child_id: str,
        inputs: dict[str, Any],
        started_at: datetime,
        child_result: RunTemplateResult,
    ) -> str | None:
        outputs = _validate_child_outputs(pin, child_result.outputs)
        detail = f"подпроцесс {pin.template_name}@{pin.template_revision}; ребёнок {child_id}"
        walk.trace.append(
            StepTrace(
                node_id=node.id,
                node_type=node.type,
                status="succeeded",
                detail=detail,
                inputs=inputs,
                outputs=outputs,
            )
        )
        walk.context["steps"][node.id] = {"output": dict(outputs)}
        await self._report_subflow_step(
            walk,
            node,
            status="succeeded",
            started_at=started_at,
            detail=detail,
            outputs=outputs,
        )
        return _next_node_id(walk.graph, node.id, walk.engine, walk.context)

    async def _materialize_child(
        self,
        walk: _Walk,
        node: SubflowNode,
        pin: SubflowPin,
        occurrence: int,
        variables: dict[str, FormValue],
    ) -> TemplateRunRequest:
        raw: dict[str, Any] = await workflow.execute_activity(
            MATERIALIZE_SUBFLOW_ACTIVITY,
            MaterializeSubflow(
                parent_id=walk.request.id,
                node_id=node.id,
                occurrence=occurrence,
                variables=variables,
            ),
            result_type=dict[str, Any],
            start_to_close_timeout=ACTIVITY_TIMEOUT,
            retry_policy=_RETRY_POLICY,
        )
        child = TemplateRunRequest.model_validate(raw)
        _verify_child_pin(walk, pin, child)
        return child

    async def _abandon_unstarted_child(
        self,
        node: SubflowNode,
        pin: SubflowPin,
        walk: _Walk,
        child_id: str,
        started_at: datetime,
    ) -> NoReturn:
        """Отмена пришла до старта ребёнка: закрыть его заявку и не запускать.

        Материализованный ребёнок не будет исполнен, поэтому его заявка не
        должна остаться ``pending`` навсегда: родитель фиксирует честный
        ``canceled`` до того, как эффект вообще мог начаться.
        """
        detail = (
            f"подпроцесс {pin.template_name}@{pin.template_revision}; "
            f"ребёнок {child_id}: родитель отменён до старта"
        )
        await _finish_run(FinishTemplateRun(run_id=child_id, status="canceled", error=detail))
        await self._report_subflow_step(
            walk, node, status="failed", started_at=started_at, detail=detail
        )
        await self._cancel_walk(walk)

    async def _run_child(
        self, child_request_id: str, child_input: RunTemplateInput
    ) -> tuple[RunTemplateResult, bool]:
        """Запустить ребёнка и дождаться его результата.

        Родительская отмена доставляет ребёнку его существующий сигнал
        ``cancel`` и ждёт завершения cleanup/компенсации ребёнка; нативный
        ``ABANDON`` не даёт жёсткой отмене убить ребёнка до сигнала. Повтор
        истории — дело native child history, а не второго механизма: конфликт
        идентичности ребёнка закрывается отказом.
        """
        child_workflow_id = f"template-run-{child_request_id}"
        try:
            handle = await workflow.start_child_workflow(
                RunTemplate.run,
                child_input,
                id=child_workflow_id,
                cancellation_type=ChildWorkflowCancellationType.ABANDON,
            )
        except WorkflowAlreadyStartedError as error:
            message = "идентичность подпроцесса уже занята; повторный старт запрещён"
            raise RuntimeError(message) from error
        cancel_task = asyncio.ensure_future(workflow.wait_condition(lambda: self._cancel_requested))
        try:
            done, _ = await asyncio.wait({handle, cancel_task}, return_when=asyncio.FIRST_COMPLETED)
            if handle in done:
                return _child_result(handle.result()), self._cancel_requested
            try:
                await handle.signal("cancel")
            except Exception:  # уже закрытый ребёнок: ждём его сохранённый результат
                workflow.logger.warning("child cancel signal failed; awaiting child result")
            return _child_result(await handle), True
        except ChildWorkflowError as error:
            return RunTemplateResult(
                status="failed", error=_error_text(error)
            ), self._cancel_requested
        finally:
            if not cancel_task.done():
                cancel_task.cancel()

    async def _report_subflow_step(  # noqa: PLR0913 — открытие и закрытие одного шага
        self,
        walk: _Walk,
        node: SubflowNode,
        *,
        status: Literal["running", "succeeded", "failed"],
        started_at: datetime,
        detail: str | None = None,
        outputs: dict[str, FormValue] | None = None,
    ) -> None:
        """Опубликовать шаг подпроцесса в существующем журнальном владельце."""
        step = RunStep(
            name=node.name or node.id,
            node_id=node.id,
            status=status,
            started_at=started_at,
            finished_at=None if status == "running" else workflow.now(),
            detail=detail,
            outputs=dict(outputs) if outputs is not None else None,
        )
        try:
            await workflow.execute_activity(
                REPORT_RUN_STEPS_ACTIVITY,
                RunStepsReport(temporal_run_id=walk.run_id, steps=[step]),
                start_to_close_timeout=ACTIVITY_TIMEOUT,
                retry_policy=_RETRY_POLICY,
            )
        except CancelledError:
            raise
        except Exception:  # журнал подпроцесса — телеметрия, а не шаг ребёнка
            workflow.logger.warning("subflow step reporting failed")

    async def _approval_node(self, node: ApprovalNode, walk: _Walk) -> str | None:
        """Провести узел ``approval`` и вернуть следующий узел.

        Решение approve/reject читается из durable-ожидания API. ``approve``
        продолжает ветку, ``reject`` завершает прогон ``failed`` без мнимого
        отката уже сделанных шагов; истечение срока и ``cancel`` терминальны.
        """
        assignees = str(walk.engine.render(node.assignees, walk.context))
        state = await self._open_decision(
            walk,
            node_id=node.id,
            kind="approval",
            assignees=assignees,
            timeout_seconds=_approval_timeout_seconds(node),
        )
        state = await self._await_decision(state)
        if self._cancel_requested or state["status"] == "canceled":
            self._cancel_requested = False
            if walk.compensate_on_exit:
                await _compensate(walk.completed, walk.trace, walk.request)
            raise _TerminalError(
                "canceled",
                walk.trace,
                f"узел '{node.id}': отменено во время согласования",
                needs_compensation=not walk.compensate_on_exit,
            )
        if state["status"] == "expired":
            detail = f"согласование не получено за {node.timeout}"
            walk.trace.append(
                StepTrace(node_id=node.id, node_type=node.type, status="failed", detail=detail)
            )
            raise _TerminalError("failed", walk.trace, f"узел '{node.id}': {detail}")
        if state["action"] == "approve":
            walk.trace.append(
                StepTrace(
                    node_id=node.id,
                    node_type=node.type,
                    status="succeeded",
                    detail=f"согласующие: {assignees}",
                )
            )
            return _next_node_id(walk.graph, node.id, walk.engine, walk.context)
        if state["action"] == "reject":
            detail = "согласование отклонено"
            walk.trace.append(
                StepTrace(node_id=node.id, node_type=node.type, status="failed", detail=detail)
            )
            raise _TerminalError("failed", walk.trace, f"узел '{node.id}': {detail}")
        message = f"узел approval '{node.id}': решение без действия approve/reject"
        raise RuntimeError(message)

    async def _action_node(self, node: ActionNode, walk: _Walk) -> str | None:
        """Провести узел действия и вернуть следующий узел.

        Входы рендерятся один раз до отчёта ``running``; ``pause``/``resume``
        повторяет именно упавший узел тем же входом, поэтому ``while`` вокруг
        попытки. Политику отказа решает ``_action_failure``.
        """
        inputs = _render_mapping(walk.engine, node.inputs, walk.context)
        occurrence = walk.action_occurrences.get(node.id, 0) + 1
        walk.action_occurrences[node.id] = occurrence
        walk.attempt_offsets[node.id] = 0
        while True:  # pause/resume повторяет именно упавший узел
            attempt_offset = walk.attempt_offsets.get(node.id, 0)
            allowance = _action_retry_policy(node.retry, node_id=node.id).maximum_attempts
            walk.attempt_offsets[node.id] = attempt_offset + allowance
            try:
                result = await _execute_action(
                    node,
                    ExecuteActionInput(
                        action=node.action,
                        node_id=node.id,
                        occurrence=occurrence,
                        name=node.name,
                        inputs=inputs,
                        attempt_offset=attempt_offset,
                        max_attempts=attempt_offset + allowance,
                        pin=action_pin(walk.request.snapshot.execution_manifest, node.action),
                    ),
                    self._await_node,
                )
            except asyncio.CancelledError:
                if not self._cancel_requested:
                    raise
                walk.trace.append(
                    StepTrace(
                        node_id=node.id,
                        node_type=node.type,
                        status="failed",
                        detail="действие прервано сигналом cancel",
                        inputs=inputs,
                    )
                )
                await self._cancel_walk(walk)
            except _StepFailedError as failure:
                outcome = await self._action_failure(node, failure, walk)
                if isinstance(outcome, RetryCurrent):
                    continue
                return outcome.next_id
            walk.trace.append(
                StepTrace(
                    node_id=node.id,
                    node_type=node.type,
                    status="succeeded",
                    detail=result.detail,
                    inputs=inputs,
                    outputs=result.outputs,
                )
            )
            walk.context["steps"][node.id] = {"output": dict(result.outputs)}
            walk.completed.append((node.id, node.action, inputs, dict(result.outputs), occurrence))
            return _next_node_id(walk.graph, node.id, walk.engine, walk.context)

    async def _action_failure(
        self, node: ActionNode, failure: _StepFailedError, walk: _Walk
    ) -> Advance | RetryCurrent:
        """Применить политику ``on_fail`` к упавшему узлу.

        ``RetryCurrent`` повторяет тот же узел (``pause`` с ``resume``);
        ``Advance(next_id)`` идёт дальше, где ``next_id`` ``None`` завершает
        ветку (``skip``/``continue``); иначе бросает ``_TerminalError``.
        ``rollback``/``cancel`` компенсируют сделанные шаги, ``fail`` (по
        умолчанию) завершает прогон без компенсации.
        """
        walk.trace.append(failure.trace)
        error_text = f"узел '{node.id}' завершился ошибкой: {failure.error}"
        if self._cancel_requested:
            await self._cancel_walk(walk, error_text)
        policy = node.on_fail or "fail"
        if policy == "pause":
            decision = await self._pause(node, walk)
            if decision == "resume":
                return RetryCurrent()
            if decision == "cancel":
                if walk.compensate_on_exit:
                    await _compensate(walk.completed, walk.trace, walk.request)
                raise _TerminalError(
                    "canceled",
                    walk.trace,
                    error_text,
                    needs_compensation=not walk.compensate_on_exit,
                ) from None
            walk.trace.append(
                StepTrace(
                    node_id=node.id,
                    node_type=node.type,
                    status="skipped",
                    detail=f"пропущен по решению skip: {failure.error}",
                )
            )
            return Advance(_next_node_id(walk.graph, node.id, walk.engine, walk.context))
        if policy == "continue":
            walk.trace.append(
                StepTrace(
                    node_id=node.id,
                    node_type=node.type,
                    status="failed",
                    detail=f"продолжено несмотря на ошибку: {failure.error}",
                )
            )
            return Advance(_next_node_id(walk.graph, node.id, walk.engine, walk.context))
        if policy == "rollback":
            if walk.compensate_on_exit:
                await _compensate(walk.completed, walk.trace, walk.request)
            raise _TerminalError(
                "failed",
                walk.trace,
                error_text,
                needs_compensation=not walk.compensate_on_exit,
            ) from None
        raise _TerminalError("failed", walk.trace, error_text) from None
