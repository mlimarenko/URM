[Documentation](README.md) · [Русский](../ru/development.md)

# Development and contributing

## Environment

| Area | Tools and version source |
| --- | --- |
| API | Rust from [`rust-toolchain.toml`](../../apps/api/rust-toolchain.toml), Cargo |
| Web | Node.js and npm; `packageManager` and scripts in [`package.json`](../../apps/web/package.json) |
| Worker | Python 3.13 and uv; [`pyproject.toml`](../../apps/worker/pyproject.toml) and `uv.lock` |
| Integration checks | Docker Compose, isolated Postgres, Temporal and required external services |

Install dependencies from the lockfiles:

```bash
npm --prefix apps/web ci
uv sync --locked --project apps/worker
```

Targets in the root [Makefile](../../Makefile):

| Command | Check |
| --- | --- |
| `make worker-test` | Python product tests |
| `make worker-verify` | Worker formatting, lint, types, tests and dependencies |
| `make web-verify` | SPA formatting, ESLint, types, tests and build |
| `make api-verify` | Rust checks and tests using a separate database |
| `make openapi-generate` | Generate OpenAPI and the TypeScript SDK from Rust |
| `make openapi-verify` | Verify reproducible OpenAPI and SDK output |
| `make verify` | Full local check set |

For API tests, set `URM_API_DATABASE_URL` to an isolated test database only.
Tests apply migrations and modify data. Never supply an operational installation's
database URL. Choose checks for the changed behavior; the full suite does not
replace observation of a real external effect.

## Change the product

1. Describe the problem and expected result in an issue, without passwords or
   personal-data exports.
2. Inspect neighboring code and preserve ownership: the API owns the database
   and authority, workers own integration calls, and the shared SDK owns plugin
   contracts.
3. Test changed behavior, including refusal when relevant to authority, secrets
   or repeated writes.
4. Regenerate OpenAPI and client types after changing the Rust API. Do not edit
   the generated SDK by hand.
5. Update both affected documentation languages and include verification
   commands in your pull request.

Start new connectors with the [SDK guide](connectors.md). Installing a package
should not require a second API or a custom executor. Externally mutating
actions must define identity, retry safety, readback and unknown-outcome handling.

## Integration checks

`make harness-up` starts test external systems; `make harness-verify` compares
their seeded data. This does not prove Windows AD behavior: the main harness
uses Samba.

`make e2e` uses an already prepared environment. Required variables and setup
are documented in [Compose](../../deploy/compose/README.md).
`make e2e-temporal` creates an isolated environment for real workflow scenarios;
`E2E_SCENARIO` selects a scenario. Never point these commands at operational
directories. Worker tests marked `contract` require live services and are
excluded from ordinary pytest by default.

For UI changes, check wide and constrained viewports, keyboard behavior,
loading, error and permission states. Tables share `DataTable`; forms share
`SchemaForm`. Do not add competing page-specific implementations.

## Public source and internal builds

Discuss public changes through
[GitHub Issues](https://github.com/mlimarenko/URM/issues) and pull requests.
Development and distribution publication are connected to GitLab; the public
repository receives a verified snapshot, not the private development history.

The internal commit format is `<type>(URM-<n>): <result>`. Ordinary working
branches and tags do not start CI. Pipelines run on merge requests into the
protected default branch (mandatory fast SPA `build:frontend` check) and on
protected default-branch pushes (version, image builds, RC promotion and
deployment). The SPA is not rebuilt separately on a protected push because the
API Dockerfile builds it. Release/build/deploy is not the same as the full local
check set. Ordinary merge requests and pushes do not run tests, Playwright,
linters, coverage or SonarQube. Tests and coverage run only from an explicit
`web`/`api` pipeline on protected develop with input `checks=tests`; a diagnostic
run does not release or deploy. SonarQube runs only from a protected develop
schedule whose description is exactly `CI: SonarQube`, without tests. A failed
diagnostic keeps its actual status. The full local gate is `make verify`.
See [releases](releases.md).
