"""Deterministic identifiers and wrapper-action inputs for managed operation runs."""

from typing import Self
from uuid import UUID

from pydantic import BaseModel, ConfigDict, Field, model_validator

from urm_worker.template_contract import ActionPin

RESOURCE_OPERATION_WORKFLOW = "urm.resource-operation"
RESOURCE_OPERATION_DRAIN_WORKFLOW = "urm.resource-operation-drain"
RESOURCE_OPERATION_SCHEDULE_ID = "urm-resource-operation-drain"
APPLY_RESOURCE_OPERATIONS_ACTIVITY = "urm.apply-resource-operations"
BIND_RESOURCE_OPERATION_ACTIVITY = "urm.bind-resource-operation"


class ResourceOperationBind(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    operation_id: UUID
    temporal_run_id: str = Field(min_length=1)
    temporal_workflow_id: str = Field(min_length=1)


class ResourceOperationStart(BaseModel):
    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)

    id: UUID
    source_id: UUID
    pin: ActionPin
    inputs: dict[str, str]

    @model_validator(mode="after")
    def wrapper_identity(self) -> Self:
        if self.pin.name != "resource.execute" or self.inputs != {"operation_id": str(self.id)}:
            raise ValueError("operation run must invoke only its managed wrapper")
        return self
