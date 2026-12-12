from __future__ import annotations

import json
import logging
import re
import sys
from collections.abc import Iterator
from typing import Any
from uuid import uuid4

import pytest

from urm_worker.logging import (
    REDACTED,
    SERVICE_NAME,
    JsonFormatter,
    configure_logging,
    error_fingerprint,
    release_identity,
    request_id_scope,
)

EXPECTED_ATTEMPT = 3
CANARY = "urm-leak-canary-logging"
FINGERPRINT_PATTERN = re.compile(r"[0-9a-f]{16}")


def _record(**extra: object) -> logging.LogRecord:
    record = logging.LogRecord(
        name="urm_worker.test",
        level=logging.INFO,
        pathname=__file__,
        lineno=1,
        msg="worker %s",
        args=("started",),
        exc_info=None,
    )
    record.__dict__.update(extra)
    return record


def _record_with_message(message: str) -> logging.LogRecord:
    record = _record()
    record.msg = message
    record.args = ()
    return record


def _failing_record(message: str) -> logging.LogRecord:
    try:
        raise RuntimeError(message)
    except RuntimeError:
        record = _record()
        record.exc_info = sys.exc_info()
    return record


def _payload(record: logging.LogRecord) -> dict[str, Any]:
    decoded: dict[str, Any] = json.loads(JsonFormatter().format(record))
    return decoded


def test_format_is_json_with_required_fields() -> None:
    payload = _payload(_record())

    assert set(payload) >= {"timestamp", "level", "logger", "message", "service.name", "release"}
    assert payload["level"] == "info"
    assert payload["logger"] == "urm_worker.test"
    assert payload["message"] == "worker started"
    assert payload["service.name"] == SERVICE_NAME
    assert payload["release"] == release_identity()
    assert payload["timestamp"].endswith("+00:00")


def test_extra_fields_are_serialized() -> None:
    payload = _payload(_record(task_queue="urm", attempt=EXPECTED_ATTEMPT))

    assert payload["task_queue"] == "urm"
    assert payload["attempt"] == EXPECTED_ATTEMPT


def test_exception_is_split_into_structured_fields() -> None:
    payload = _payload(_failing_record("boom"))

    assert payload["exception.type"] == "RuntimeError"
    assert payload["exception.message"] == "boom"
    assert "RuntimeError: boom" in str(payload["exception.stacktrace"])
    assert FINGERPRINT_PATTERN.fullmatch(str(payload["error.fingerprint"]))
    assert "exception" not in payload


def test_one_error_class_at_one_site_keeps_one_fingerprint() -> None:
    first = _payload(_failing_record("boom"))["error.fingerprint"]
    second = _payload(_failing_record("boom"))["error.fingerprint"]
    other = _payload(_failing_record("rejected"))["error.fingerprint"]

    assert first == second
    assert first != other


def test_ids_and_numbers_do_not_split_one_fingerprint() -> None:
    first = error_fingerprint(RuntimeError, RuntimeError(f"grant {uuid4()} failed after 42"), None)
    second = error_fingerprint(RuntimeError, RuntimeError(f"grant {uuid4()} failed after 7"), None)

    assert first == second


def test_scrubbing_masks_credentials_in_the_message_and_in_extra_values() -> None:
    record = _record_with_message(f"login rejected password={CANARY}")
    record.__dict__["authorization"] = f"Bearer {CANARY}-bearer"

    payload = _payload(record)

    assert CANARY not in json.dumps(payload)
    assert payload["message"] == f"login rejected password={REDACTED}"
    assert payload["authorization"] == f"Bearer {REDACTED}"


def test_scrubbing_masks_the_canary_inside_an_exception() -> None:
    payload = _payload(_failing_record(f"provider refused secret://{CANARY}-ref"))

    assert CANARY not in json.dumps(payload)
    assert f"secret://{REDACTED}" in str(payload["exception.message"])


def test_request_id_is_logged_only_inside_a_scope() -> None:
    assert "request_id" not in _payload(_record())

    with request_id_scope("run-42"):
        assert _payload(_record())["request_id"] == "run-42"

    with request_id_scope(None):
        assert "request_id" not in _payload(_record())

    assert "request_id" not in _payload(_record())


def test_release_identity_prefers_the_build_revision(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("URM_GIT_REVISION", " 7f3a9b2c ")
    assert release_identity() == "7f3a9b2c"

    monkeypatch.setenv("URM_GIT_REVISION", "  ")
    assert release_identity() != ""
    assert release_identity() != "7f3a9b2c"


@pytest.fixture
def _restore_root_logger() -> Iterator[None]:
    root = logging.getLogger()
    handlers = root.handlers[:]
    level = root.level
    try:
        yield
    finally:
        root.handlers[:] = handlers
        root.setLevel(level)


@pytest.mark.usefixtures("_restore_root_logger")
def test_configure_logging_installs_single_json_handler() -> None:
    configure_logging("warning")
    root = logging.getLogger()

    assert len(root.handlers) == 1
    assert isinstance(root.handlers[0].formatter, JsonFormatter)
    assert root.level == logging.WARNING
