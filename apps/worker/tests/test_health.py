from __future__ import annotations

import json
import urllib.error
import urllib.request
from collections.abc import Iterator
from http import HTTPStatus

import pytest

from urm_worker.health import HealthServer


@pytest.fixture
def server() -> Iterator[HealthServer]:
    running = HealthServer("127.0.0.1", 0)
    running.start()
    try:
        yield running
    finally:
        running.stop()


def _get(port: int, path: str) -> tuple[int, bytes]:
    with urllib.request.urlopen(f"http://127.0.0.1:{port}{path}", timeout=5) as response:
        return int(response.status), response.read()


def test_healthz_returns_ok_and_readyz_tracks_readiness(server: HealthServer) -> None:
    status, body = _get(server.port, "/healthz")
    assert status == HTTPStatus.OK
    assert json.loads(body) == {"status": "ok"}

    with pytest.raises(urllib.error.HTTPError) as starting:
        _get(server.port, "/readyz")
    assert starting.value.code == HTTPStatus.SERVICE_UNAVAILABLE

    server.set_ready(True)
    ready_status, ready_body = _get(server.port, "/readyz")
    assert ready_status == HTTPStatus.OK
    assert json.loads(ready_body) == {"status": "ok"}

    server.set_ready(False)
    with pytest.raises(urllib.error.HTTPError) as stopping:
        _get(server.port, "/readyz")
    assert stopping.value.code == HTTPStatus.SERVICE_UNAVAILABLE


def test_unknown_path_returns_not_found(server: HealthServer) -> None:
    with pytest.raises(urllib.error.HTTPError) as caught:
        _get(server.port, "/metrics")

    assert caught.value.code == HTTPStatus.NOT_FOUND


def test_stopped_server_refuses_connections() -> None:
    running = HealthServer("127.0.0.1", 0)
    running.start()
    port = running.port
    assert _get(port, "/healthz")[0] == HTTPStatus.OK

    running.stop()

    with pytest.raises(OSError, match=r"refused|reset|closed"):
        _get(port, "/healthz")
