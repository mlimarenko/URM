"""Разбор очередей: свежий экземпляр собирается без импорта графа модулей.

Песочница воркфлоу импортирует граф модулей воркера заново на каждый новый
экземпляр. Разбор поднимается расписанием с шагом в секунду, поэтому эта цена
платилась каждую секунду и насыщала ядро воркера: 0.44 с на исполнение в
развёрнутом воркере против 0.001 с вне песочницы (URM-285) — активации
задерживались до срабатывания детектора взаимоблокировок. Здесь проверяется
наблюдаемое следствие выбора: сборка свежего экземпляра разбора дешева, а сам
разбор по-прежнему делает ровно один шаг activity и возвращает его итог.
"""

from __future__ import annotations

import time

import pytest
from temporalio import activity, workflow
from temporalio.testing import WorkflowEnvironment
from temporalio.worker import UnsandboxedWorkflowRunner, Worker
from temporalio.worker.workflow_sandbox import SandboxedWorkflowRunner

from urm_worker.resource_operation_contract import (
    APPLY_RESOURCE_OPERATIONS_ACTIVITY,
    RESOURCE_OPERATION_DRAIN_WORKFLOW,
)
from urm_worker.resource_operation_workflows import ResourceOperationDrain
from urm_worker.resource_read_contract import APPLY_RESOURCE_READS_ACTIVITY, RESOURCE_READS_WORKFLOW
from urm_worker.template_contract import (
    APPLY_TEMPLATE_RUN_REQUESTS_ACTIVITY,
    DRAIN_TEMPLATE_RUNS_WORKFLOW,
    TemplateRunStartResult,
)
from urm_worker.workflows import DrainTemplateRuns, ResourceReadDrain

_QUEUE = "drain-fresh-instance"

#: Экземпляр разбора обязан собираться из готовых модулей, а не поднимать их
#: заново. Замер: 0.001 с без песочницы против 0.11 с с ней на локальном
#: воркере и 0.44 с на развёрнутом; предел оставляет сотни раз запаса под
#: медленную CI-машину и всё ещё отделяет импорт графа от создания объекта.
FRESH_INSTANCE_BUDGET_SECONDS = 0.02

_DRAINS = (ResourceReadDrain, ResourceOperationDrain, DrainTemplateRuns)

_calls: list[str] = []


@activity.defn(name=APPLY_RESOURCE_READS_ACTIVITY)
async def _apply_resource_reads() -> int:
    _calls.append(APPLY_RESOURCE_READS_ACTIVITY)
    return 2


@activity.defn(name=APPLY_RESOURCE_OPERATIONS_ACTIVITY)
async def _apply_resource_operations() -> int:
    _calls.append(APPLY_RESOURCE_OPERATIONS_ACTIVITY)
    return 3


@activity.defn(name=APPLY_TEMPLATE_RUN_REQUESTS_ACTIVITY)
async def _apply_template_run_requests() -> TemplateRunStartResult:
    _calls.append(APPLY_TEMPLATE_RUN_REQUESTS_ACTIVITY)
    return TemplateRunStartResult(started=1)


@pytest.fixture(autouse=True)
def _forget_calls() -> None:
    _calls.clear()


@pytest.mark.asyncio
@pytest.mark.parametrize("definition", _DRAINS)
async def test_fresh_drain_instance_does_not_reimport_the_worker_modules(
    definition: type,
) -> None:
    """Свежий экземпляр разбора не платит за импорт графа модулей воркера.

    Раннер выбирается по объявлению воркфлоу — так же, как это делает воркер,
    поэтому возвращённая песочница снова упрётся в этот предел.
    """
    defn = workflow._Definition.must_from_class(definition)
    runner = SandboxedWorkflowRunner() if defn.sandboxed else UnsandboxedWorkflowRunner()
    runner.prepare_workflow(defn)  # прогрев: первый вызов поднимает модули процесса
    samples = []
    for _ in range(3):
        started = time.perf_counter()
        runner.prepare_workflow(defn)
        samples.append(time.perf_counter() - started)
    assert min(samples) < FRESH_INSTANCE_BUDGET_SECONDS


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("workflow_type", "activity_name", "expected"),
    [
        (RESOURCE_READS_WORKFLOW, APPLY_RESOURCE_READS_ACTIVITY, 2),
        (RESOURCE_OPERATION_DRAIN_WORKFLOW, APPLY_RESOURCE_OPERATIONS_ACTIVITY, 3),
        (
            DRAIN_TEMPLATE_RUNS_WORKFLOW,
            APPLY_TEMPLATE_RUN_REQUESTS_ACTIVITY,
            TemplateRunStartResult(started=1).model_dump(mode="json"),
        ),
    ],
)
async def test_fresh_drain_runs_exactly_one_step(
    temporal_env: WorkflowEnvironment,
    workflow_type: str,
    activity_name: str,
    expected: object,
) -> None:
    """Свежее исполнение разбора делает один шаг и возвращает его итог."""
    async with Worker(
        temporal_env.client,
        task_queue=_QUEUE,
        workflows=list(_DRAINS),
        activities=[
            _apply_resource_reads,
            _apply_resource_operations,
            _apply_template_run_requests,
        ],
    ):
        result = await temporal_env.client.execute_workflow(
            workflow_type,
            id=f"{workflow_type}-fresh",
            task_queue=_QUEUE,
        )
    assert result == expected
    assert _calls == [activity_name]
