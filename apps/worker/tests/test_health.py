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


@pytest.mark.parametrize("path", ["/healthz", "/readyz"])
def test_health_paths_return_ok(server: HealthServer, path: str) -> None:
    status, body = _get(server.port, path)

    assert status == HTTPStatus.OK
    assert json.loads(body) == {"status": "ok"}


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
