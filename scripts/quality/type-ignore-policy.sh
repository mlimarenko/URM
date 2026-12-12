#!/usr/bin/env bash
set -euo pipefail

# Запускать из apps/worker.

policy_status=0
grep -r -n -E '^[[:space:]]*#[[:space:]]*type:[[:space:]]*ignore\b' \
  --include='*.py' --exclude-dir=.venv --exclude-dir=.git --exclude-dir=.cache . \
  || policy_status=$?

case "$policy_status" in
  0) echo 'Module-scope "# type: ignore" is forbidden; use a targeted "# type: ignore[code]" with a reason.' >&2; exit 1 ;;
  1) ;;
  *) echo 'Python suppression policy scan failed.' >&2; exit "$policy_status" ;;
esac
