"""Plan resource intent and execute an approved operation through managed activities."""

from uuid import UUID

from pydantic import BaseModel, ConfigDict, Field

from urm_worker.plugins import ActionContext, action
from urm_worker.plugins.resources import (
    ResourceExecutionReceipt,
    ResourceOperationIntent,
    ResourcePlanReceipt,
)


class ExecuteResourceOperation(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    operation_id: UUID = Field(title="Resource operation ID")


#: Пример ответа планирования для dry-run: каталожный шаблон с узлом
#: ``resource.plan`` иначе не проходит пробный прогон, потому что предпросмотр
#: подставляет объявленный пример вместо вызова обработчика.
_EXAMPLE_PLAN: dict[str, object] = {
    "operation_id": "00000000-0000-4000-8000-000000000000",
    "plan": {
        "guarantee": "observed_write",
        "allowed_attributes": ["display_name"],
        "preconditions": {"version": None, "expectations": {}},
        "serialization": "urm_object",
        "limitations": [],
        "changes": [
            {
                "attribute": "display_name",
                "before": None,
                "after": "Example Person",
                "redacted": False,
            }
        ],
        "destination": None,
        "initial_account_state": None,
    },
}

#: Пример ответа исполнения для dry-run: та же подстановка, без вызова
#: обработчика и без обращения к API за операцией.
_EXAMPLE_EXECUTION: dict[str, object] = {
    "status": "applied",
    "resource": None,
    "changed_attributes": ["display_name"],
    "ref": {
        "source_id": "00000000-0000-4000-8000-000000000000",
        "resource_type": "user",
        "external_id": "00000000-0000-4000-8000-000000000001",
    },
}


@action(
    "resource.plan",
    inputs=ResourceOperationIntent,
    outputs=ResourcePlanReceipt,
    example_output=_EXAMPLE_PLAN,
)
async def plan(ctx: ActionContext, inputs: ResourceOperationIntent) -> ResourcePlanReceipt:
    """Plan intent through the managed run activity."""
    if ctx.resource_plan is None:
        raise RuntimeError("Resource planning requires a managed run activity")
    return await ctx.resource_plan(inputs)


@action(
    "resource.execute",
    inputs=ExecuteResourceOperation,
    outputs=ResourceExecutionReceipt,
    example_output=_EXAMPLE_EXECUTION,
)
async def execute(ctx: ActionContext, inputs: ExecuteResourceOperation) -> ResourceExecutionReceipt:
    """Execute the operation through its current policy and durable effect lease."""
    if ctx.resource_operation is None:
        raise RuntimeError("Resource operations require a managed run activity")
    return await ctx.resource_operation(inputs.operation_id)
