#!/usr/bin/env bash
set -euo pipefail

# Запускать из apps/api.

policy_status=0
grep -r -n -E '^[[:space:]]*#![[:space:]]*\[[[:space:]]*(allow[[:space:]]*\([^)]*(dead_code|unused|warnings|unreachable_pub|clippy::(all|pedantic))|cfg_attr[[:space:]]*\([^]]*allow[[:space:]]*\([^)]*(dead_code|unused|warnings|unreachable_pub|clippy::(all|pedantic)))' \
  --include='*.rs' --exclude-dir=target --exclude-dir=.git --exclude-dir=.cache --exclude-dir=vendor . \
  || policy_status=$?

case "$policy_status" in
  0) echo 'Crate-wide lint suppression is forbidden; use a targeted item-level allow with a reason.' >&2; exit 1 ;;
  1) ;;
  *) echo 'Rust suppression policy scan failed.' >&2; exit "$policy_status" ;;
esac
