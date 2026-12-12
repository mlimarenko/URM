#!/usr/bin/env bash
set -euo pipefail

# Запускать из apps/web.

policy_status=0
grep -r -n -E '^[[:space:]]*(/\*[[:space:]]*eslint-disable([[:space:]]*\*/|[[:space:]])|//[[:space:]]*@ts-nocheck([[:space:]]|$))' \
  --include='*.js' --include='*.jsx' --include='*.ts' --include='*.tsx' --include='*.vue' \
  --exclude-dir=.git --exclude-dir=node_modules --exclude-dir=dist --exclude-dir=build --exclude-dir=.next --exclude-dir=coverage . \
  || policy_status=$?

case "$policy_status" in
  0) echo 'Blanket eslint-disable and @ts-nocheck directives are forbidden; use a targeted suppression with a reason.' >&2; exit 1 ;;
  1) ;;
  *) echo 'Frontend suppression policy scan failed.' >&2; exit "$policy_status" ;;
esac
