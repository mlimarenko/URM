#!/usr/bin/env bash
set -euo pipefail

# Coverage в CI и cargo test локально дают один полный прогон. Его статус
# и приватный лог потребляет secret-leak-gate, не компилируя второе дерево.
: "${REPORT_DIR:?REPORT_DIR is required}"
[[ "$REPORT_DIR" == /* ]] || { echo "REPORT_DIR must be absolute" >&2; exit 1; }
(( $# > 0 )) || { echo "test command is required" >&2; exit 1; }
umask 077
mkdir -p "$REPORT_DIR"
for file in run.exit test.log; do
    : > "$REPORT_DIR/$file"
    chmod 600 "$REPORT_DIR/$file"
done
printf 'running\n' > "$REPORT_DIR/run.exit"
if "$@" > "$REPORT_DIR/test.log" 2>&1; then
    status=0
else
    status=$?
fi
printf '%s\n' "$status" > "$REPORT_DIR/run.exit"
if (( status != 0 )); then
    echo "API test run failed; private diagnostics are in REPORT_DIR/test.log" >&2
fi
exit "$status"
