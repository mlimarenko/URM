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
_NOT_FOUND_BODY = json.dumps({"status": "not found"}, separators=(",", ":")).encode()


class _HealthRequestHandler(BaseHTTPRequestHandler):
    """Отвечает 200 на health-пути и 404 на всё остальное."""

    server_version = "urm-worker"
    protocol_version = "HTTP/1.1"

    def do_GET(self) -> None:
        if self.path in HEALTH_PATHS:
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
        self._server = ThreadingHTTPServer((host, port), _HealthRequestHandler)
        self._server.daemon_threads = True
        self._thread = threading.Thread(
            target=self._server.serve_forever,
            name="urm-worker-health",
            daemon=True,
        )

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
