"""Trusted mounted plugin starter: prepare an onboarding handle.

Save this file as ``/opt/urm/plugins/onboarding/__init__.py``. The worker scans
``/opt/urm/plugins`` for Python packages at startup, so restart the worker after
adding or changing it. Mounted plugins are trusted Python code with the worker's
privileges; review changes before mounting them.

The action is ``onboarding.prepare`` with ``login`` (required string) and
``department`` (string, default ``"IT"``). A dry run returns ``example_output``
without calling the handler.
"""

from __future__ import annotations

from pydantic import BaseModel, ConfigDict, Field

from urm_worker.plugins import ActionContext, action


class PrepareInput(BaseModel):
    """Inputs for preparing one onboarding handle."""

    model_config = ConfigDict(extra="forbid", str_strip_whitespace=True)

    login: str = Field(min_length=1, max_length=100, description="New account login")
    department: str = Field(
        default="IT",
        min_length=1,
        max_length=100,
        description="Target department",
    )


class PrepareOutput(BaseModel):
    """Typed result of ``onboarding.prepare``."""

    model_config = ConfigDict(extra="forbid")

    handle: str = Field(description="Normalized department/login handle")


@action(
    "onboarding.prepare",
    inputs=PrepareInput,
    outputs=PrepareOutput,
    example_output={"handle": "it/ada"},
)
async def prepare(_ctx: ActionContext, inputs: PrepareInput) -> PrepareOutput:
    """Compose the onboarding handle without external calls or side effects."""
    handle = f"{inputs.department.casefold()}/{inputs.login.casefold()}"
    return PrepareOutput(handle=handle)
