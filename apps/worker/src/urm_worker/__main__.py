"""``python -m urm_worker``."""

from __future__ import annotations

import sys

from urm_worker.cli import run

if __name__ == "__main__":
    sys.exit(run())
