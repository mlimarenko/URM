from __future__ import annotations

import os
import subprocess
import sys

from urm_worker.cli import EXIT_BAD_CONFIG


def test_module_entrypoint_reports_bad_config() -> None:
    env = {key: value for key, value in os.environ.items() if not key.startswith("URM_WORKER_")}
    env["URM_WORKER_HEALTH_LISTEN"] = "oops"

    completed = subprocess.run(
        [sys.executable, "-m", "urm_worker"],
        capture_output=True,
        text=True,
        env=env,
        timeout=60,
        check=False,
    )

    assert completed.returncode == EXIT_BAD_CONFIG
    assert "URM_WORKER_HEALTH_LISTEN" in completed.stderr
