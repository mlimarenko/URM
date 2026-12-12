#!/usr/bin/env bash
set -euo pipefail

mode="${1:-verify}"
case "$mode" in
  generate|verify) ;;
  *) printf 'Expected generate or verify, got %s\n' "$mode" >&2; exit 2 ;;
esac

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
temporary="$(mktemp -d "${TMPDIR:-/tmp}/urm-openapi.XXXXXXXX")"
trap 'rm -rf -- "$temporary"' EXIT

# Export from Rust even when only the frontend artifact appears to have changed.
(cd "$root/apps/api" && cargo run --locked --quiet --bin export-openapi) > "$temporary/openapi.json"
npm --prefix "$root/apps/web" run openapi:generate -- \
  --input "$temporary/openapi.json" --output "$temporary/generated/schema.ts"

if [[ "$mode" == verify ]]; then
  json_status=0
  sdk_status=0
  diff -u "$root/apps/api/openapi.json" "$temporary/openapi.json" || json_status=$?
  diff -ru "$root/apps/web/src/api/generated" "$temporary/generated" || sdk_status=$?
  if (( json_status > 1 || sdk_status > 1 )); then
    printf 'OpenAPI comparison failed: JSON=%s SDK=%s\n' "$json_status" "$sdk_status" >&2
    exit 2
  fi
  expected="$root/.ci/openapi-expected"
  rm -rf -- "$expected"
  if (( json_status != 0 || sdk_status != 0 )); then
    mkdir -p "$expected/generated"
    cp "$temporary/openapi.json" "$expected/openapi.json"
    cp "$temporary/generated/schema.ts" "$expected/generated/schema.ts"
    printf 'OpenAPI JSON: %s\n' "$( (( json_status == 0 )) && printf match || printf mismatch )"
    printf 'TypeScript SDK: %s\n' "$( (( sdk_status == 0 )) && printf match || printf mismatch )"
    printf 'Expected artifacts: .ci/openapi-expected/\n'
    exit 1
  fi
  printf 'OpenAPI JSON: match\nTypeScript SDK: match\n'
else
  # Publish both artifacts only after both generators have succeeded.
  if [[ -e "$root/apps/web/src/api/generated" ]]; then
    mv "$root/apps/web/src/api/generated" "$temporary/previous-generated"
  fi
  mv "$temporary/generated" "$root/apps/web/src/api/generated"
  cp "$temporary/openapi.json" "$root/apps/api/openapi.json"
fi
