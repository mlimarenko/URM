<p align="center">
  <img src="./docs/assets/urm-mark.svg" alt="URM mark" width="96">
</p>

<h1 align="center">URM</h1>
<p align="center">A self-hosted User Resources Manager for identity lifecycle, temporary access governance, and durable Temporal workflows.</p>

<p align="center">
  <a href="https://github.com/mlimarenko/URM/stargazers"><img src="https://img.shields.io/github/stars/mlimarenko/URM?style=flat-square&amp;logo=github&amp;color=e3a008" alt="GitHub stars"></a>
  <a href="https://github.com/mlimarenko/URM/releases"><img src="https://img.shields.io/github/v/release/mlimarenko/URM?style=flat-square&amp;logo=github&amp;color=16855b" alt="Latest release"></a>
  <a href="https://github.com/mlimarenko/URM/issues"><img src="https://img.shields.io/github/issues/mlimarenko/URM?style=flat-square&amp;logo=github&amp;color=3178c6" alt="Open issues"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-MIT-7654c4?style=flat-square" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="./apps/api/Cargo.toml"><img src="https://img.shields.io/badge/API-Rust-b84f2b?style=flat-square&amp;logo=rust" alt="Rust API"></a>
  <a href="./apps/worker/pyproject.toml"><img src="https://img.shields.io/badge/Worker-Python_Temporal-0f9d58?style=flat-square&amp;logo=temporal" alt="Python Temporal worker"></a>
  <a href="./apps/web/package.json"><img src="https://img.shields.io/badge/Portal-React_TypeScript-3178c6?style=flat-square&amp;logo=react" alt="React and TypeScript"></a>
  <a href="./deploy/compose/docker-compose.yml"><img src="https://img.shields.io/badge/PostgreSQL-18-4169e1?style=flat-square&amp;logo=postgresql" alt="PostgreSQL"></a>
  <a href="./docs/en/providers.md"><img src="https://img.shields.io/badge/LDAP-Keycloak-385a92?style=flat-square&amp;logo=keycloak&amp;logoColor=white" alt="LDAP and Keycloak connectors"></a>
</p>

<p align="center">
  <a href="./docs/en/UI-TOUR.md">UI Tour</a> · <a href="./docs/en/README.md">English docs</a> · <a href="./docs/ru/README.md">Документация на русском</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="./docs/assets/hero.png">
    <img src="./docs/assets/hero.gif" width="1180" alt="URM operational overview, process graph editor with parallel/join/approval blocks, live run graph, and dark theme.">
  </picture>
  <br>
  <sub>Current UI with anonymized data. See the <a href="./docs/en/UI-TOUR.md">visual UI tour</a> (<a href="./docs/ru/UI-TOUR.md">на русском</a>).</sub>
</p>

When a teammate joins, changes teams, or leaves, one request can provision a directory account, create a mailbox, grant SSO groups, notify owners, and enforce expirations across the systems you already run. Your directories and providers stay the source of truth while Temporal guarantees durable execution, human approvals, and step-level rollback.

## Build and run workflows visually

Describe each operational workflow in the visual DAG editor (`Diagram` or keyboard-accessible `List` view), publish an immutable revision with pinned connector manifests, and track every execution on a synchronized timeline and live run graph:

- **DAG authoring & execution:** Compose `action`, `condition`, `wait`, `set`, `form`, `approval`, `subflow`, `parallel` fan-out, and `join` barrier blocks with validation diagnostics, focus dimming, drop-to-edge insertion, and port-to-port wiring.
- **Event-driven Temporal runtime:** PostgreSQL `LISTEN/NOTIFY` wakes internal runners immediately without poll lag, `RunTemplate` uses signal-driven Temporal waits (no 30-second sleep loops), and `sync` traffic is isolated onto dedicated worker queues (`WorkerPools`).
- **Compensable automation:** Failed steps pass forward `prior_outputs` into undo actions so directory and mailbox changes roll back cleanly.
- **Time-bound access & audit:** Grant expiring memberships with staged notifications, review inactive accounts, inspect step logs and tool outputs, and audit every API decision.

## Quick start

Deploy URM locally or on a Docker host with Docker Engine (Compose v2) and Python 3. Run the installer from a checkout or clone directly into `./urm`:

```sh
sh install.sh --auth local
```

Available authentication modes work out of the box with no code edits or rebuilds:

| Mode | Command | Intended use |
| --- | --- | --- |
| Built-in local admin | `sh install.sh --auth local` | Fast local or single-tenant startup; generates strong random secrets and `admin` credentials in `deploy/compose/.env` (`0600`). |
| External OIDC / PKCE | `sh install.sh --auth oidc --oidc-issuer https://idp.example.com/realms/main --oidc-client-id urm --public-url https://urm.example.com` | Production SSO; supports confidential clients or public PKCE clients (omit `--oidc-client-secret`), dynamic JWKS key-rotation refresh, and custom scope/claim mapping. |
| Full proof harness | `sh install.sh --auth harness` | Local sandbox with Keycloak, Samba AD, OpenLDAP, Stalwart Mail, Mailpit, and seeded synthetic accounts. |

Open `http://127.0.0.1:8080` once `http://127.0.0.1:8080/readyz` returns `200 OK`. Private encryption and session keys are stored once in `deploy/compose/.env` (mode `0600`); `generate-env.py` uses exclusive creation (`O_EXCL`) and refuses to overwrite existing keys.

## Configuration

| Variable | Default | Purpose |
| --- | --- | --- |
| `URM_LOCAL_ADMIN_USERNAME`, `URM_LOCAL_ADMIN_PASSWORD` | unset | Explicit local administrator credentials; enabled independently of or alongside OIDC. |
| `URM_OIDC_ISSUER`, `URM_OIDC_CLIENT_ID`, `URM_OIDC_REDIRECT_URI` | unset | OpenID Connect authorization code + PKCE endpoints (blank Compose defaults are treated as unset). |
| `URM_OIDC_CLIENT_SECRET` | unset | Optional client secret; omit for PKCE public clients. |
| `URM_OIDC_SCOPES` | `profile email` | Comma- or space-separated scopes requested alongside `openid`. |
| `URM_OIDC_GROUPS_CLAIM` | `groups` | Claim or dotted JSON path (`realm_access.roles`) used to map IdP groups to URM roles. |
| `URM_OIDC_DISPLAY_NAME_CLAIM` | `preferred_username` | Claim or dotted JSON path used for principal display names. |
| `URM_TRUSTED_PROXY_CIDRS` | unset | Comma-separated proxy IPs/CIDRs trusted for `X-Forwarded-For` rate-limit keys and `X-Forwarded-Proto: https` HSTS. |
| `URM_SESSION_COOKIE_SECURE` | `false` (Compose) / `true` (prod) | Controls `Secure` session cookies and default HSTS emission. |
| `URM_API_DB_MAX_CONNECTIONS` | `10` | Postgres connection pool cap (`1..=200`). |
| `URM_WORKER_WORKFLOW_CONCURRENCY` | default | Max concurrent Temporal workflow tasks per worker. |
| `URM_WORKER_ACTIVITY_CONCURRENCY` | default | Max concurrent connector/template activities per worker. |
| `URM_WORKER_SYNC_CONCURRENCY` | default | Dedicated inventory-sync queue concurrency. |
| `URM_WORKER_TEMPORAL_TLS_CA`, `..._CERT`, `..._KEY` | unset | Optional mTLS/TLS PEM paths for Temporal gRPC connections. |

## Architecture

| Path | Role |
| --- | --- |
| `apps/api` | Rust control plane (`axum` + `sqlx`): owns PostgreSQL schema/state, RBAC, envelope-encrypted secrets, OpenAPI contract, `/readyz` checks, `LISTEN/NOTIFY` SSE wakeups, and serves the built SPA. |
| `apps/web` | React 19 + TypeScript + Vite portal: process graph DAG editor, live run graph, people directory, access grants, audit log, and light/dark UI. |
| `apps/worker` | Python 3.13 + Temporal worker: executes workflow graphs on isolated template/sync task queues, pooled HTTP transport, chunked `sync_source_direct`, and trusted connector plugins. |
| `deploy/compose` | Self-contained Compose stack (`postgres:18-trixie`, `temporalio/auto-setup`, `api`, `worker`, plus optional `ops` and `harness` profiles). |
| `docs/{en,ru}` | Bilingual operational guides, security contracts, connector SDK docs, and UI tours. |
| `templates` | Versioned starter workflow catalog and opt-in examples. |

## Documentation

| Topic | English | Русский |
| --- | --- | --- |
| Visual walkthrough | [UI Tour](docs/en/UI-TOUR.md) | [Обзор интерфейса](docs/ru/UI-TOUR.md) |
| Install, configure and upgrade | [Installation](docs/en/installation.md) | [Установка](docs/ru/installation.md) |
| Architecture and execution model | [Architecture](docs/en/architecture.md) | [Архитектура](docs/ru/architecture.md) |
| Graphs and workflow contract | [Workflows](docs/en/workflows.md) | [Процессы](docs/ru/workflows.md) |
| Authentication and secrets | [Security](docs/en/security.md) | [Безопасность](docs/ru/security.md) |
| Built-in providers and limits | [Providers](docs/en/providers.md) | [Провайдеры](docs/ru/providers.md) |
| Connector SDK | [Connectors](docs/en/connectors.md) | [Коннекторы](docs/ru/connectors.md) |
| Access governance | [Access](docs/en/access.md) | [Доступы](docs/ru/access.md) |
| Development and verification | [Development](docs/en/development.md) | [Разработка](docs/ru/development.md) |

## Provider boundaries

Directory and connector capabilities differ across backends. Read [provider boundaries](docs/en/providers.md) before designing mutating workflows: Windows AD writes use ADWS/Kerberos under explicit non-atomic semantics, while OpenLDAP read-only inventories refuse group/membership writes. Never connect demonstration `harness` directories to organizational workflows.

## Development

Run `make help` for targets (`make api-verify`, `make web-verify`, `make worker-verify`, `make openapi-verify`, `make ci-verify`). See [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md), and [CHANGELOG.md](CHANGELOG.md).

## License

URM's own code is [MIT-licensed](LICENSE); third-party notices live in [`docs/third-party-notices/`](docs/third-party-notices/README.md).
