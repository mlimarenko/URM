"""Точка входа воркера."""

from __future__ import annotations

import asyncio
import logging
import sys

from pydantic import ValidationError

from urm_worker.config import format_config_error, load_config
from urm_worker.logging import configure_logging
from urm_worker.metrics import configure_metrics, shutdown_metrics
from urm_worker.runner import main
from urm_worker.telemetry import configure_telemetry, shutdown_telemetry

EXIT_OK = 0
EXIT_FAILED = 1
EXIT_BAD_CONFIG = 2
EXIT_INTERRUPTED = 130

_LOGGER = logging.getLogger("urm_worker")


def run() -> int:
    """Прочитать конфигурацию и запустить воркер. Возвращает код выхода процесса."""
    try:
        config = load_config()
    except ValidationError as error:
        sys.stderr.write(format_config_error(error) + "\n")
        return EXIT_BAD_CONFIG
    configure_logging(config.log_level)
    configure_telemetry()
    configure_metrics()
    try:
        asyncio.run(main(config))
    except KeyboardInterrupt:
        # Обычный путь Ctrl-C: без трассировки и без записи об ошибке.
        return EXIT_INTERRUPTED
    except BaseException:
        # Падение вне activity: одна запись с типом, текстом и стеком, код 1.
        _LOGGER.exception("worker stopped on an unhandled exception")
        return EXIT_FAILED
    finally:
        shutdown_metrics()
        shutdown_telemetry()
    return EXIT_OK
