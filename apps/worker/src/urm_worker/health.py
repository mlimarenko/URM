"""Health-эндпоинты воркера на stdlib ``http.server``."""

from __future__ import annotations

import json
import logging
import threading
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

_LOGGER = logging.getLogger(__name__)

HEALTH_PATHS = ("/healthz", "/readyz")
_OK_BODY = json.dumps({"status": "ok"}, separators=(",", ":")).encode()
_STARTING_BODY = json.dumps({"status": "starting"}, separators=(",", ":")).encode()
_NOT_FOUND_BODY = json.dumps({"status": "not found"}, separators=(",", ":")).encode()


class _HealthHTTPServer(ThreadingHTTPServer):
    def __init__(self, server_address: tuple[str, int]) -> None:
        self._ready = False
        self._ready_lock = threading.Lock()
        super().__init__(server_address, _HealthRequestHandler)

    def set_ready(self, ready: bool) -> None:
        with self._ready_lock:
            self._ready = ready

    def is_ready(self) -> bool:
        with self._ready_lock:
            return self._ready


class _HealthRequestHandler(BaseHTTPRequestHandler):
    """Отвечает 200 на /healthz, 503/200 по готовности на /readyz и 404 на всё остальное."""

    server_version = "urm-worker"
    protocol_version = "HTTP/1.1"

    def do_GET(self) -> None:
        if self.path == "/healthz":
            self._respond(HTTPStatus.OK, _OK_BODY)
        elif self.path == "/readyz":
            server = self.server
            if isinstance(server, _HealthHTTPServer) and not server.is_ready():
                self._respond(HTTPStatus.SERVICE_UNAVAILABLE, _STARTING_BODY)
            else:
                self._respond(HTTPStatus.OK, _OK_BODY)
        else:
            self._respond(HTTPStatus.NOT_FOUND, _NOT_FOUND_BODY)

    def _respond(self, status: HTTPStatus, body: bytes) -> None:
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format: str, *args: object) -> None:
        _LOGGER.debug(format % args, extra={"component": "health"})


class HealthServer:
    """HTTP-сервер health-эндпоинтов, работающий в отдельном потоке."""

    def __init__(self, host: str, port: int) -> None:
        self._server = _HealthHTTPServer((host, port))
        self._server.daemon_threads = True
        self._thread = threading.Thread(
            target=self._server.serve_forever,
            name="urm-worker-health",
            daemon=True,
        )

    @property
    def is_ready(self) -> bool:
        """Whether the worker has completed startup initialization."""
        return self._server.is_ready()

    def set_ready(self, ready: bool) -> None:
        """Transition the readiness gate returned by ``/readyz``."""
        self._server.set_ready(ready)

    @property
    def port(self) -> int:
        """Фактический порт (важно при привязке к порту 0)."""
        return int(self._server.server_address[1])

    def start(self) -> None:
        """Запустить приём запросов."""
        self._thread.start()

    def stop(self) -> None:
        """Остановить сервер и дождаться завершения потока."""
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=5)
