#!/usr/bin/env python3
"""Verify an isolated run's request-owned snapshot, typed trace and secret boundary."""

from __future__ import annotations

import asyncio
import json
import os
import sys
from pathlib import Path
from typing import Any
from uuid import UUID

from temporalio.client import Client, WorkflowHandle, WorkflowHistory


def execution_snapshot(history: WorkflowHistory, workflow_id: str) -> dict[str, Any]:
    starts = [
        event.workflow_execution_started_event_attributes
        for event in history.events
        if event.HasField("workflow_execution_started_event_attributes")
    ]
    if len(starts) != 1 or len(starts[0].input.payloads) != 1:
        raise AssertionError("expected one request-owned workflow input")
    payload = starts[0].input.payloads[0]
    if payload.metadata.get("encoding") != b"json/plain":
        raise AssertionError("workflow input is not JSON")
    request = json.loads(payload.data)
    if not isinstance(request, dict):
        raise AssertionError("workflow input is not an object")
    request_id = str(UUID(request["id"]))
    snapshot = request.get("snapshot")
    if (
        workflow_id != f"template-run-{request_id}"
        or not isinstance(snapshot, dict)
        or snapshot.get("template_run_request_id") != request_id
        or not isinstance(request.get("template_name"), str)
        or not request["template_name"]
        or type(request.get("template_revision")) is not int
        or request["template_revision"] < 1
    ):
        raise AssertionError("workflow snapshot does not match its request provenance")
    return snapshot


async def verify(receipt_path: str) -> None:
    receipt = json.loads(Path(receipt_path).read_text())
    client = await Client.connect(
        os.environ["URM_WORKER_TEMPORAL_ADDRESS"],
        namespace=os.environ.get("URM_WORKER_TEMPORAL_NAMESPACE", "default"),
    )
    handle = client.get_workflow_handle(
        receipt["workflowId"],
        run_id=receipt["temporalRunId"],
        result_type=dict,
    )
    history = await handle.fetch_history()
    execution_snapshot(history, receipt["workflowId"])
    if receipt.get("kind") == "confirmation":
        password = os.environ["E2E_SYNTHETIC_PASSWORD"].encode()
        if not password or any(password in event.SerializeToString() for event in history.events):
            raise AssertionError("plaintext launch secret in confirmation history")
        result = await handle.result()
        if result["status"] != "succeeded":
            raise AssertionError("confirmation run did not succeed")
        expected = [
            "confirm_identity",
            "create_account",
            "resolve_account",
            "grant_access",
            "create_mailbox",
            "send_credentials",
        ]
        if [step["node_id"] for step in result["trace"]] != expected:
            raise AssertionError("confirmation history lost or duplicated a step")
        print("OK: confirmation trace exactly once, no plaintext launch secret")
        return
    await verify_forms(history, handle)


async def verify_forms(
    history: WorkflowHistory, handle: WorkflowHandle[Any, dict[str, Any]]
) -> None:
    if any(b"form-canary-" in event.SerializeToString() for event in history.events):
        raise AssertionError("plaintext late-form secret in Temporal history")
    result = await handle.result()
    if result["status"] != "succeeded":
        raise AssertionError("sequential form run did not succeed")
    consumers = [step for step in result["trace"] if step["node_id"] == "consume"]
    if len(consumers) != 1 or consumers[0]["inputs"] != {
        "count": 7,
        "enabled": False,
        "groups": ["one"],
    }:
        raise AssertionError("typed A/B answers were not consumed exactly once")
    values = consumers[0]["inputs"]
    if (
        type(values["count"]) is not int
        or type(values["enabled"]) is not bool
        or type(values["groups"]) is not list
    ):
        raise AssertionError("A/B answers lost native JSON types")
    for node in ("a", "b", "secret-consumer", "effect"):
        if sum(step["node_id"] == node for step in result["trace"]) != 1:
            raise AssertionError("sequential form trace duplicated or lost a node")
    print("OK: same workflow/run, native integer/boolean/list consumption, no plaintext secret")


if __name__ == "__main__":
    if len(sys.argv[1:]) != 1:
        raise SystemExit("expected one isolated run receipt path")
    asyncio.run(asyncio.wait_for(verify(sys.argv[1]), timeout=60))
