"""Single-action operation entrypoint using the existing run reporter and action journal."""

from datetime import timedelta
from uuid import UUID

from temporalio import workflow
from temporalio.common import RetryPolicy
from temporalio.exceptions import ActivityError, ApplicationError

from urm_worker.resource_operation_contract import (
    APPLY_RESOURCE_OPERATIONS_ACTIVITY,
    BIND_RESOURCE_OPERATION_ACTIVITY,
    RESOURCE_OPERATION_DRAIN_WORKFLOW,
    RESOURCE_OPERATION_WORKFLOW,
    ResourceOperationBind,
    ResourceOperationStart,
)
from urm_worker.run_contract import REPORT_RUN_ACTIVITY, RunReport
from urm_worker.template_contract import EXECUTE_ACTION_ACTIVITY, ExecuteActionInput


@workflow.defn(name=RESOURCE_OPERATION_WORKFLOW)
class RunResourceOperation:
    @workflow.run
    async def run(self, operation_id: str) -> None:
        info = workflow.info()
        started_at = workflow.now()
        bound = await workflow.execute_activity(
            BIND_RESOURCE_OPERATION_ACTIVITY,
            ResourceOperationBind(
                operation_id=UUID(operation_id),
                temporal_run_id=info.run_id,
                temporal_workflow_id=info.workflow_id,
            ),
            result_type=ResourceOperationStart,
            start_to_close_timeout=timedelta(seconds=20),
            retry_policy=RetryPolicy(maximum_attempts=3),
        )
        if not isinstance(bound, ResourceOperationStart) or str(bound.id) != operation_id:
            raise ApplicationError("Operation binding mismatch", non_retryable=True)
        report = RunReport(
            temporal_workflow_id=info.workflow_id,
            temporal_run_id=info.run_id,
            workflow_type=RESOURCE_OPERATION_WORKFLOW,
            source_id=str(bound.source_id),
            status="running",
            started_at=started_at,
        )
        await workflow.execute_activity(
            REPORT_RUN_ACTIVITY,
            report,
            start_to_close_timeout=timedelta(seconds=20),
            retry_policy=RetryPolicy(maximum_attempts=3),
        )
        try:
            await workflow.execute_activity(
                EXECUTE_ACTION_ACTIVITY,
                ExecuteActionInput(
                    action="resource.execute",
                    inputs=dict(bound.inputs),
                    pin=bound.pin,
                    node_id="operation",
                    occurrence=1,
                    max_attempts=1,
                ),
                # Claim, two bounded reads, effect and completion have separate deadlines.
                start_to_close_timeout=timedelta(seconds=120),
                retry_policy=RetryPolicy(maximum_attempts=1),
            )
        except ActivityError:
            await workflow.execute_activity(
                REPORT_RUN_ACTIVITY,
                report.model_copy(
                    update={
                        "status": "failed",
                        "finished_at": workflow.now(),
                        "error": "Resource operation failed",
                    }
                ),
                start_to_close_timeout=timedelta(seconds=20),
                retry_policy=RetryPolicy(maximum_attempts=3),
            )
            raise ApplicationError("Resource operation failed", non_retryable=True) from None
        await workflow.execute_activity(
            REPORT_RUN_ACTIVITY,
            report.model_copy(update={"status": "succeeded", "finished_at": workflow.now()}),
            start_to_close_timeout=timedelta(seconds=20),
            retry_policy=RetryPolicy(maximum_attempts=3),
        )


@workflow.defn(name=RESOURCE_OPERATION_DRAIN_WORKFLOW, sandboxed=False)
class ResourceOperationDrain:
    """Один разбор очереди операций: activity стартует воркфлоу на каждую
    непогашенную операцию.

    Вне песочницы: исполнение поднимается раз в секунду, а импорт графа
    модулей на каждый новый экземпляр дороже самого шага (URM-285). Тело
    остаётся без состояния и без импортов приложения — именно их ловит
    песочница, поэтому остальные воркфлоу из неё не выведены.
    """

    @workflow.run
    async def run(self) -> int:
        result = await workflow.execute_activity(
            APPLY_RESOURCE_OPERATIONS_ACTIVITY,
            start_to_close_timeout=timedelta(seconds=30),
            retry_policy=RetryPolicy(maximum_attempts=1),
            result_type=int,
        )
        if type(result) is not int:
            raise ValueError("invalid operation drain count")
        return result
