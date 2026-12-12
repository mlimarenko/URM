from __future__ import annotations

import json
from uuid import uuid4

import httpx
import pytest

from urm_worker.internal_api import (
    ClaimedResourceOperation,
    ResourceOperationEndpoint,
    SecretResolutionError,
)
from urm_worker.plugins import SecretRef
from urm_worker.template_contract import ActionPin


@pytest.mark.asyncio
async def test_scoped_secret_resolver_never_falls_back() -> None:
    operation, lease = uuid4(), uuid4()
    calls: list[tuple[str, dict[str, str]]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        payload = json.loads(request.content)
        calls.append((request.url.path, payload))
        if payload["name"] == "foreign-owned":
            return httpx.Response(404, json={"error": "fixture-plaintext"})
        return httpx.Response(200, json={"name": payload["name"], "value": "fixture-plaintext"})

    endpoint = ResourceOperationEndpoint(
        temporal_run_id="run/id",
        step_id=str(uuid4()),
        attempt=1,
        pin=ActionPin(
            name="resource.execute",
            package="fixture",
            content_digest="sha256:" + "a" * 64,
            inputs_schema={},
            outputs_schema={},
            form_check=False,
            undo=None,
        ),
        api_url="http://api.invalid",
        internal_token="test-token",
        transport=httpx.MockTransport(handler),
    )
    claim = ClaimedResourceOperation.model_construct(operation_id=operation, lease_id=lease)
    resolve = endpoint.scoped_secret_resolver(claim)
    await resolve(SecretRef("secret://person-owned"))
    await resolve(SecretRef("secret://configuration"))
    foreign_ref = SecretRef("secret://foreign-owned")
    with pytest.raises(SecretResolutionError, match="resource secret resolution failed") as error:
        await resolve(foreign_ref)
    assert str(error.value) == "resource secret resolution failed"
    expected_call_count = 3
    assert len(calls) == expected_call_count
    for path, payload in calls:
        assert path.endswith(f"/resource-operations/{operation}/secret")
        assert payload["lease_id"] == str(lease)
        assert "fixture-plaintext" not in json.dumps(payload)
