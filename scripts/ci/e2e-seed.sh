#!/bin/sh
set -eu

node apps/web/e2e/oidc-fixtures/seed-role-mappings.mjs
node apps/web/e2e/oidc-fixtures/seed-people.mjs
node apps/web/e2e/oidc-fixtures/seed-access-grants-report.mjs
node apps/web/e2e/oidc-fixtures/seed-sources.mjs
node apps/web/e2e/oidc-fixtures/seed-template-run.mjs
node apps/web/e2e/oidc-fixtures/seed-runs.mjs
node apps/web/e2e/oidc-fixtures/seed-run-cancel.mjs
node apps/web/e2e/oidc-fixtures/seed-offboarding.mjs
