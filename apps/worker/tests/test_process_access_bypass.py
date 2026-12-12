"""Raw membership writers cannot bypass the managed-access command boundary."""

from __future__ import annotations

import sys
from pathlib import Path
from unittest.mock import AsyncMock

import pytest
from temporalio.exceptions import ApplicationError

from urm_worker import template_activities
from urm_worker.plugins import loader
from urm_worker.template_contract import ActionExecutable, ActionPin, ExecuteActionInput


@pytest.mark.asyncio
@pytest.mark.parametrize("action", ["directory.add_to_groups", "directory.remove_from_groups"])
@pytest.mark.parametrize("compensate", [False, True])
async def test_raw_membership_valid_pin_refused_before_resolution(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, action: str, compensate: bool
) -> None:
    package = tmp_path / "membership"
    package.mkdir()
    (package / "__init__.py").write_text(
        "from pydantic import BaseModel\nfrom urm_worker.plugins import action\n"
        "CALLS = []\nclass Inputs(BaseModel):\n    value: str\n"
        "class Outputs(BaseModel):\n    value: str\n"
        f'@action("{action}", inputs=Inputs, outputs=Outputs)\n'
        "async def write(ctx, inputs):\n    CALLS.append(inputs.value)\n"
        "    return Outputs(value=inputs.value)\n"
        '@action("process.forward", inputs=Inputs, outputs=Outputs, '
        f'undo="{action}")\n'
        "async def forward(ctx, inputs):\n    return Outputs(value=inputs.value)\n"
    )
    monkeypatch.setattr(loader, "_IDENTITIES", loader._IDENTITIES.copy())
    monkeypatch.setattr(loader, "_ROOTS", loader._ROOTS.copy())
    monkeypatch.setattr(sys, "meta_path", sys.meta_path.copy())
    monkeypatch.setattr(loader, "PLUGIN_DIRECTORY", tmp_path)
    monkeypatch.setattr(loader, "entry_points", lambda **_kwargs: ())
    manifest = loader.load_manifest().plugins[0]
    specs = {spec.name: spec for spec in manifest.actions}

    def executable(name: str) -> ActionExecutable:
        spec = specs[name]
        return ActionExecutable(
            name=name,
            package=manifest.package,
            content_digest=manifest.content_digest,
            inputs_schema=spec.inputs.model_json_schema(),
            outputs_schema=spec.outputs.model_json_schema(),
            form_check=spec.form_check,
        )

    name = "process.forward" if compensate else action
    pin = ActionPin(
        **executable(name).model_dump(), undo=executable(action) if compensate else None
    )
    resolver = AsyncMock(return_value={"value": "safe"})
    monkeypatch.setattr(template_activities, "resolve_action_inputs", resolver)
    runner = template_activities.run_compensation if compensate else template_activities.run_action
    payload = ExecuteActionInput(
        occurrence=1,
        node_id="write",
        action=name,
        inputs={"value": "safe"},
        pin=pin,
        max_attempts=1,
    )
    with pytest.raises(ApplicationError) as refusal:
        await runner(
            payload,
            api_url="http://unused.invalid",
            internal_token="test",
            token="test",
        )
    assert refusal.value.type == "ManagedAccessRequired"
    assert refusal.value.non_retryable
    resolver.assert_not_called()
    module = sys.modules[specs[action].handler.__module__]
    assert module.CALLS == []
