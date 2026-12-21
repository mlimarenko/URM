"""Dry-run графа: то же ядро интерпретатора, но без побочных эффектов.

Исполнитель проходит тот же граф теми же помощниками узлов, что и настоящий
воркфлоу (``run_template._advance_node`` / ``_next_node_id`` / ``_render_mapping``
и общий ``ExpressionEngine``), и отличается ровно исполнителем действий:
узел ``action`` не зовёт activity и не вызывает обработчик плагина, а берёт у
плагина ``example_output`` через единственный вход
``ActionSpec.invoke(dry_run=True)``. Поэтому обработчики не вызываются,
``ctx.secret`` не разрешается, а ``undo`` покрыт тем же ``invoke``
(``template_activities.run_compensation``). Единственное сетевое обращение —
чтение конфигурации названного источника через ту же worker-границу, что у
боевого вызова (``resolve_action_inputs`` → ``GET /internal/sources``): это
чтение своего API, а не вызов внешней системы и не побочный эффект.

Выражения считаются по реальным переменным запроса и форме запуска, а
``example_output`` валидируется схемой ``outputs`` там же, где подставляется:
трасса не описывает выход, который боевой путь отверг бы. Трасса — по шагу на
каждый посещённый узел, с вычисленными входами и выходом действия.

Dry-run — activity, а не Temporal-воркфлоу: отдельного ``@workflow.defn`` нет,
то же ядро исполняется в процессе воркера. Ядро (``RunTemplate``) при этом
остаётся единственным путём настоящего прогона и доказано реплеем
(``tests/test_dry_run.py::test_recorded_run_replays_through_the_interpreter_core``).
"""

from __future__ import annotations

import copy
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from typing import TYPE_CHECKING, Any, Literal, Never, Protocol, TypeIs

from urm_worker.expressions import ExpressionEngine
from urm_worker.graph import (
    ActionNode,
    ApprovalNode,
    ConditionNode,
    FormNode,
    Graph,
    JoinNode,
    Node,
    ParallelNode,
    SetNode,
    SubflowNode,
    WaitNode,
)
from urm_worker.plugins import ActionContext, ActionSpec, SecretRef, find_action
from urm_worker.run_template import (
    _advance_node,
    _error_text,
    _next_node_id,
    _render_mapping,
)
from urm_worker.template_contract import (
    ActionExecutable,
    ActionPin,
    RunTemplateInput,
    StepTrace,
    action_pin,
    evaluate_graph_outputs,
    frozen_child_input,
)

if TYPE_CHECKING:
    from urm_worker.template_activities import SourceConfigResolver


#: Найденное по имени действие: тот же поиск, что у боевого узла.
class ActionFinder(Protocol):
    def __call__(self, name: str, *, expected: ActionExecutable | None = None) -> ActionSpec: ...


def _forbidden_secret(ref: SecretRef) -> Never:
    """Резолвер dry-run: обращение к секрету — дефект предпросмотра, не сбой.

    Обработчик в dry-run не вызывается, поэтому эта ветка недостижима; она
    стоит как доказательство «секрет не разрешается»: попытка разрешения не
    вернёт значение и не сходит в API, а уронит dry-run с именем ссылки.
    Функция синхронная: она бросает до любого ``await``, поэтому ``Never`` —
    её честный тип возврата, а не сопрограмма, которую никто не ждёт.
    """
    message = f"dry-run не разрешает секреты: {ref!r}"
    raise AssertionError(message)


def _no_wait(_delay: timedelta) -> None:
    """Dry-run не спит: ``wait`` только фиксирует вычисленный момент.

    Возвращает ``None``, и ``_advance_node`` не ждёт: у ожидания один
    потребитель, а dry-run подменяет сон, не заводя второй путь ожидания.
    """
    return None


@dataclass(frozen=True)
class DryRunOutcome:
    """Итог dry-run: состояние, трасса с вычисленными входами и текст отказа.

    ``started_at``/``finished_at`` — метки прогона для отчёта API; в dry-run это
    часы процесса, а не ``workflow.now()``, потому что воркфлоу не запускается.
    """

    status: Literal["succeeded", "failed"]
    trace: list[StepTrace]
    error: str | None = None
    started_at: datetime = field(default_factory=lambda: datetime.now(UTC))
    finished_at: datetime | None = None
    #: Вычисленные выходы графа; пусто, если выходов нет или предпросмотр
    #: остановлен интерактивным узлом.
    outputs: dict[str, Any] = field(default_factory=dict)
    #: Узел, на котором предпросмотр остановился из-за будущих ответов.
    stopped_at: str | None = None


async def _run_action(
    action: str,
    pin: ActionPin | None,
    inputs: dict[str, Any],
    *,
    find_action: ActionFinder,
    resolve_source: SourceConfigResolver | None = None,
) -> tuple[str, dict[str, Any]]:
    """Выход действия в dry-run: ``example_output`` и его безопасная сводка.

    Вход проходит ту же единственную границу, что и боевой вызов
    (``template_activities.resolve_action_inputs``): названный источник
    резолвится в конфигурацию, но секреты не разрешаются — обработчик dry-run
    не вызывает. ``summarize``/``redact_outputs`` берутся у activity лениво —
    так ``template_activities`` может импортировать ``run_dry_run`` без цикла.
    """
    # Ленивый импорт разрывает цикл: template_activities импортирует
    # run_dry_run, а сводка/очистка секретов живут в нём.
    from urm_worker.template_activities import (  # noqa: PLC0415
        redact_outputs,
        resolve_action_inputs,
        summarize,
    )

    if pin is None:
        raise ValueError("Код действия не закреплён за снимком заявки.")
    spec = find_action(action, expected=pin)
    ctx = ActionContext(secret_resolver=_forbidden_secret)
    resolved = await resolve_action_inputs(
        inputs, resolve_source=resolve_source, secret_resolver=None
    )
    result = await spec.invoke(ctx, resolved, dry_run=True)
    return summarize(spec, result), redact_outputs(spec, result)


def _stop_preview(
    node: Node, trace: list[StepTrace], proposal: dict[str, Any] | None
) -> TypeIs[FormNode]:
    """Record the form whose future answers are unknown and stop the preview."""
    if isinstance(node, FormNode):
        trace.append(
            StepTrace(
                node_id=node.id,
                node_type=node.type,
                name=node.name,
                status="planned",
                detail="Ответы формы будут получены при исполнении.",
                inputs=proposal,
            )
        )
        # Future answers are unknown: do not fabricate values or execute
        # dependent effects/edges in the preview.
        return True
    return False


async def _preview_action(
    node: ActionNode,
    pin: ActionPin | None,
    inputs: dict[str, Any],
    *,
    find_action: ActionFinder,
    resolve_source: SourceConfigResolver | None,
) -> StepTrace:
    from urm_worker.template_activities import (  # noqa: PLC0415 — circular import
        sanitize_schema_inputs,
        sanitize_untyped_inputs,
    )

    safe_inputs = (
        sanitize_schema_inputs(pin.inputs_schema, inputs)
        if pin is not None
        else sanitize_untyped_inputs(inputs)
    )
    try:
        detail, outputs = await _run_action(
            node.action, pin, inputs, find_action=find_action, resolve_source=resolve_source
        )
    except Exception as error:
        return StepTrace(
            node_id=node.id,
            node_type=node.type,
            status="failed",
            detail=_error_text(error),
            inputs=safe_inputs,
        )
    return StepTrace(
        node_id=node.id,
        node_type=node.type,
        status="succeeded",
        detail=detail,
        inputs=safe_inputs,
        outputs=outputs,
    )


def _preview_action_outputs(trace: StepTrace) -> dict[str, Any]:
    """Require the preview payload before exposing it to downstream expressions."""
    if trace.outputs is None:
        raise ValueError("successful action preview has no outputs")
    return dict(trace.outputs)


def _form_proposal(
    node: Node, request: RunTemplateInput, engine: ExpressionEngine, context: Mapping[str, object]
) -> dict[str, Any] | None:
    if not isinstance(node, FormNode):
        return None
    # Break the existing dry-run/activity import cycle.
    from urm_worker.template_activities import evaluate_form_prefill  # noqa: PLC0415

    manifest = request.snapshot.execution_manifest
    return evaluate_form_prefill(node, manifest.late_forms[node.id], engine, context)


@dataclass
class _PreviewContext:
    request: RunTemplateInput
    engine: ExpressionEngine
    context: dict[str, Any]
    trace: list[StepTrace]
    occurrences: dict[str, int]
    find_action: ActionFinder
    resolve_source: SourceConfigResolver | None
    clock: Callable[[], datetime]


async def _advance_preview(
    node: ActionNode | ApprovalNode | ConditionNode | SetNode | SubflowNode | WaitNode,
    graph: Graph,
    state: _PreviewContext,
) -> tuple[str | None, bool, bool]:
    if isinstance(node, ActionNode):
        step_trace = await _preview_action(
            node,
            action_pin(state.request.snapshot.execution_manifest, node.action),
            _render_mapping(state.engine, node.inputs, state.context),
            find_action=state.find_action,
            resolve_source=state.resolve_source,
        )
        state.trace.append(step_trace)
        if step_trace.status == "failed":
            return None, True, False
        state.context["steps"][node.id] = {"output": _preview_action_outputs(step_trace)}
    elif isinstance(node, SubflowNode):
        planned = await _preview_subflow(
            node,
            state.request,
            state.engine,
            state.context,
            state.occurrences,
            find_action=state.find_action,
            resolve_source=state.resolve_source,
            clock=state.clock,
        )
        state.trace.append(planned.trace)
        if planned.failed:
            return None, True, False
        if planned.stopped:
            return None, False, True
        state.context["steps"][node.id] = {"output": planned.outputs}
    elif isinstance(node, ApprovalNode):
        assignees = str(state.engine.render(node.assignees, state.context))
        state.trace.append(
            _sanitize_untyped_trace(
                StepTrace(
                    node_id=node.id,
                    node_type=node.type,
                    status="succeeded",
                    detail=f"согласующие: {assignees}",
                    inputs={"assignees": assignees},
                )
            )
        )
    else:
        step_trace, next_id = await _advance_node(
            node, graph, state.engine, state.context, now=state.clock, sleep=_no_wait
        )
        state.trace.append(_sanitize_untyped_trace(step_trace))
        return next_id, False, False
    return _next_node_id(graph, node.id, state.engine, state.context), False, False


async def _preview_node(
    node: Node, graph: Graph, state: _PreviewContext
) -> tuple[str | None, bool, bool]:
    if isinstance(node, ParallelNode):
        return await _preview_parallel(node, graph, state)
    if isinstance(node, JoinNode):
        state.trace.append(
            StepTrace(
                node_id=node.id,
                node_type=node.type,
                status="succeeded",
                detail="параллельные ветки сошлись",
            )
        )
        return _next_node_id(graph, node.id, state.engine, state.context), False, False
    proposal = _form_proposal(node, state.request, state.engine, state.context)
    if _stop_preview(node, state.trace, proposal):
        return node.id, False, True
    next_id, failed, stopped = await _advance_preview(node, graph, state)
    if stopped:
        return node.id, False, True
    return next_id, failed, stopped


async def _walk_preview(
    start_id: str,
    graph: Graph,
    state: _PreviewContext,
    *,
    stop_at_joins: bool = False,
) -> tuple[str | None, bool, bool]:
    node_id = start_id
    while True:
        node = graph.node(node_id)
        if stop_at_joins and isinstance(node, JoinNode):
            return node.id, False, False
        next_id, failed, stopped = await _preview_node(node, graph, state)
        if failed or stopped or next_id is None:
            return next_id, failed, stopped
        node_id = next_id


async def _preview_parallel(
    node: ParallelNode,
    graph: Graph,
    state: _PreviewContext,
) -> tuple[str | None, bool, bool]:
    branches = graph.outgoing(node.id)
    state.trace.append(
        StepTrace(
            node_id=node.id,
            node_type=node.type,
            status="succeeded",
            detail=f"разветвление: {len(branches)} ветки",
        )
    )
    join_targets: set[str] = set()
    merged_vars = dict(state.context.get("vars", {}))
    merged_steps = dict(state.context.get("steps", {}))
    for edge in branches:
        assert edge.to is not None
        branch_state = _PreviewContext(
            request=state.request,
            engine=state.engine,
            context=copy.deepcopy(state.context),
            trace=[],
            occurrences=state.occurrences,
            find_action=state.find_action,
            resolve_source=state.resolve_source,
            clock=state.clock,
        )
        next_id, failed, stopped = await _walk_preview(
            edge.to, graph, branch_state, stop_at_joins=True
        )
        state.trace.extend(branch_state.trace)
        branch_vars = branch_state.context.get("vars")
        if isinstance(branch_vars, dict):
            merged_vars.update(branch_vars)
        branch_steps = branch_state.context.get("steps")
        if isinstance(branch_steps, dict):
            merged_steps.update(branch_steps)
        if failed or stopped:
            state.context["vars"] = merged_vars
            state.context["steps"] = merged_steps
            return next_id, failed, stopped
        if next_id is not None:
            join_targets.add(next_id)
    state.context["vars"] = merged_vars
    state.context["steps"] = merged_steps
    if not join_targets:
        return None, False, False
    if len(join_targets) > 1:
        raise RuntimeError(f"parallel '{node.id}': ветки сошлись в разных join")
    return next(iter(join_targets)), False, False


async def run_dry_run(
    request: RunTemplateInput,
    *,
    find_action: ActionFinder = find_action,
    now: Callable[[], datetime] | None = None,
    resolve_source: SourceConfigResolver | None = None,
) -> DryRunOutcome:
    """Пройти граф без побочных эффектов и вернуть трассу с вычисленными входами.

    Контекст выражений — тот же, что у боевого прогона: ``vars`` из
    замороженного снимка заявки, ``form`` — из переменных формы запуска,
    ``steps`` наполняется выходами пройденных узлов. Переменные формы не
    подменяют установочные: это разные уровни. ``now`` подменяем, чтобы узел
    ``wait`` не обращался к ``workflow.now()``. ``resolve_source`` — тот же
    резолвер имени источника, что у боевого вызова: dry-run идёт общей границей
    ``resolve_action_inputs``, поэтому имя источника не доезжает до
    типизированной схемы действия строкой.
    """
    clock = now or (lambda: datetime.now(UTC))
    started_at = clock()
    engine = ExpressionEngine(salt=request.id)
    context: dict[str, Any] = {
        "vars": dict(request.snapshot.install_vars),
        "form": dict(request.variables),
        "steps": {},
        "run": {"id": request.id, "now": started_at.isoformat()},
    }
    graph: Graph = request.snapshot.graph
    trace: list[StepTrace] = []
    node_id = graph.start
    stopped_at: str | None = None
    state = _PreviewContext(request, engine, context, trace, {}, find_action, resolve_source, clock)
    try:
        stop_node, failed, stopped = await _walk_preview(node_id, graph, state)
        if failed:
            detail = trace[-1].detail if trace else "dry-run failed"
            return DryRunOutcome("failed", trace, detail, started_at, clock())
        if stopped:
            stopped_at = stop_node
    except Exception as error:  # ошибка выражения — терминальный отказ dry-run
        text = _error_text(error)
        failed_node = trace[-1].node_id if trace else node_id
        trace.append(
            StepTrace(
                node_id=failed_node,
                node_type=graph.node(failed_node).type,
                status="failed",
                detail=text,
            )
        )
        return DryRunOutcome("failed", trace, text, started_at, clock())

    if stopped_at is not None:
        return DryRunOutcome("succeeded", trace, None, started_at, clock(), stopped_at=stopped_at)
    try:
        outputs = evaluate_graph_outputs(graph, engine, context)
    except Exception as error:
        text = f"выходы процесса не вычислены: {_error_text(error)}"
        return DryRunOutcome("failed", trace, text, started_at, clock())
    return DryRunOutcome("succeeded", trace, None, started_at, clock(), outputs=outputs)


@dataclass(frozen=True)
class _PlannedSubflow:
    """Итог предпросмотра закреплённого ребёнка без материализации."""

    trace: StepTrace
    outputs: dict[str, Any]
    failed: bool = False
    stopped: bool = False


async def _preview_subflow(  # noqa: PLR0913 — контракт ребёнка и подменяемых часов
    node: SubflowNode,
    request: RunTemplateInput,
    engine: ExpressionEngine,
    context: Mapping[str, object],
    occurrences: dict[str, int],
    *,
    find_action: ActionFinder,
    resolve_source: SourceConfigResolver | None,
    clock: Callable[[], datetime],
) -> _PlannedSubflow:
    """Пройти ребёнка тем же frozen-интерпретатором, без материализации.

    Ребёнок получает закреплённые тело/манифест пина и унаследованные
    установочные переменные; обработчики действий не вызываются, потому что
    вложенный dry-run использует тот же ``example_output``. Остановка ребёнка на
    интерактивном узле останавливает и родителя: будущих ответов нет.
    """
    pin = request.snapshot.execution_manifest.subflows.get(node.id)
    if pin is None:
        detail = f"узел '{node.id}': закреплённый подпроцесс не найден"
        return _PlannedSubflow(
            StepTrace(node_id=node.id, node_type=node.type, status="failed", detail=detail),
            {},
            failed=True,
        )
    occurrence = occurrences.get(node.id, 0) + 1
    occurrences[node.id] = occurrence
    inputs = _render_mapping(engine, node.inputs, context)
    child_input = frozen_child_input(
        pin,
        request_id=f"{request.id}:subflow:{node.id}:{occurrence}",
        variables=inputs,
        install_vars=request.snapshot.install_vars,
    )
    child = await run_dry_run(
        child_input,
        find_action=find_action,
        now=clock,
        resolve_source=resolve_source,
    )
    detail = f"подпроцесс {pin.template_name}@{pin.template_revision}"
    if child.status == "failed":
        failure = child.error or "подпроцесс завершился failed"
        return _PlannedSubflow(
            StepTrace(
                node_id=node.id,
                node_type=node.type,
                status="failed",
                detail=f"{detail}: {failure}",
                inputs=inputs,
            ),
            {},
            failed=True,
        )
    if child.stopped_at is not None:
        return _PlannedSubflow(
            StepTrace(
                node_id=node.id,
                node_type=node.type,
                status="planned",
                detail=f"{detail}: ожидание ответа на узле '{child.stopped_at}'",
                inputs=inputs,
            ),
            {},
            stopped=True,
        )
    return _PlannedSubflow(
        StepTrace(
            node_id=node.id,
            node_type=node.type,
            status="succeeded",
            detail=detail,
            inputs=inputs,
            outputs=child.outputs,
        ),
        dict(child.outputs),
    )


def _sanitize_untyped_trace(trace: StepTrace) -> StepTrace:
    """Mask the recorded payload without changing the interpreter's context."""
    from urm_worker.template_activities import sanitize_untyped_inputs  # noqa: PLC0415

    return trace.model_copy(
        update={
            "inputs": sanitize_untyped_inputs(trace.inputs) if trace.inputs is not None else None,
            "outputs": sanitize_untyped_inputs(trace.outputs)
            if trace.outputs is not None
            else None,
        }
    )


__all__ = ["DryRunOutcome", "run_dry_run"]
