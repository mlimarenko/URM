<p align="center">
  <img src="./docs/assets/urm-mark.svg" alt="URM mark" width="96">
</p>

<h1 align="center">URM</h1>
<p align="center">A self-hosted User Resources Manager for identity lifecycle, temporary access governance, and durable Temporal workflows.</p>

<p align="center">
  <a href="https://github.com/mlimarenko/URM/stargazers"><img src="https://img.shields.io/github/stars/mlimarenko/URM?style=flat-square&amp;logo=github&amp;color=e3a008" alt="GitHub stars"></a>
  <a href="https://github.com/mlimarenko/URM/releases"><img src="https://img.shields.io/github/v/release/mlimarenko/URM?style=flat-square&amp;logo=github&amp;color=16855b" alt="Latest release"></a>
  <a href="https://github.com/mlimarenko/URM/issues"><img src="https://img.shields.io/github/issues/mlimarenko/URM?style=flat-square&amp;logo=github&amp;color=3178c6" alt="Open issues"></a>
  <a href="https://hub.docker.com/r/pipingspace/urm-api"><img src="https://img.shields.io/docker/pulls/pipingspace/urm-api?style=flat-square&amp;logo=docker&amp;logoColor=white&amp;color=2496ed" alt="Docker pulls for pipingspace/urm-api"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-MIT-7654c4?style=flat-square" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="./apps/api/Cargo.toml"><img src="https://img.shields.io/badge/API-Rust_1.101.0-b84f2b?style=flat-square&amp;logo=rust" alt="Rust API 1.101.0 (MSRV 1.99)"></a>
  <a href="./apps/worker/pyproject.toml"><img src="https://img.shields.io/badge/Worker-Python_3.13_%7C_Temporal_1.35.0-0f9d58?style=flat-square&amp;logo=temporal" alt="Python 3.13 Temporal worker (Temporal SDK 1.35.0 locked; server 1.29.3)"></a>
  <a href="./apps/web/package.json"><img src="https://img.shields.io/badge/Portal-React_19.3.1_%7C_TypeScript_5.9.3-3178c6?style=flat-square&amp;logo=react" alt="React 19.3.1 and TypeScript 5.9.3 portal"></a>
  <a href="./deploy/compose/docker-compose.yml"><img src="https://img.shields.io/badge/PostgreSQL-19-4169e1?style=flat-square&amp;logo=postgresql" alt="PostgreSQL 19 runtime image"></a>
  <a href="./docs/en/providers.md"><img src="https://img.shields.io/badge/LDAP-Keycloak_26.7.3-385a92?style=flat-square&amp;logo=keycloak&amp;logoColor=white" alt="LDAP connectors and Keycloak 26.7.3"></a>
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

## Grant access and follow the outcome

Open **People**, select a person and choose **Grant access**. Pick groups from one or more accounts, optionally set an expiry and confirm once. URM checks each group separately. **History** shows who granted or revoked access, what changed in the directory and which run handled the request.

- Delegate specific accounts and groups without giving operators control of the source. See [access permissions](docs/en/access.md).
- Use the published onboarding and offboarding processes for Active Directory and Keycloak. Offboarding revokes managed grants across all sources but disables only the selected account. Unmanaged memberships and roles remain intact.
- Build processes in the diagram or keyboard-accessible list. The diagram arranges blocks automatically. Select **Connect** and choose the next block, or select a transition to edit its condition. Open **Legend** for the symbols.
- Open your user menu to change the language or theme. Use **Runs** to inspect individual steps. A failed step does not automatically undo earlier changes.

## Quick start

For a new installation, use Docker Engine with Compose v2 and Python 3. Run the installer from a checkout:

**Upgrading from PostgreSQL 18?** Migrate the URM and Temporal databases before starting the PostgreSQL 19 stack. Do not remove the old volume. See [Installation and upgrades](docs/en/installation.md#upgrade-and-restore).

```sh
git clone https://github.com/mlimarenko/URM.git
cd URM
sh install.sh --auth local
```

Available authentication modes work out of the box with no code edits or rebuilds:

| Mode | Command | Intended use |
| --- | --- | --- |
| Built-in local admin | `sh install.sh --auth local` | Fast local or single-tenant startup; generates strong random secrets and `admin` credentials in `deploy/compose/.env` (`0600`). |
| External OIDC / PKCE | `sh install.sh --auth oidc --oidc-issuer https://idp.example.com/realms/main --oidc-client-id urm --public-url https://urm.example.com` | Production SSO; supports confidential clients or public PKCE clients (omit `--oidc-client-secret`), dynamic JWKS key-rotation refresh, and custom scope/claim mapping. |
| Full proof harness | `sh install.sh --auth harness` | Local sandbox with Keycloak, Samba AD, OpenLDAP, Stalwart Mail, Mailpit, and seeded synthetic accounts. |

Open `http://127.0.0.1:8080` once `http://127.0.0.1:8080/readyz` returns `200 OK`. Private encryption and session keys are stored once in `deploy/compose/.env` (mode `0600`); `generate-env.py` uses exclusive creation (`O_EXCL`) and refuses to overwrite existing keys.

## Docker images

The installer builds from source. To use published Linux amd64 images instead, check out a release and use the same version for [API and portal](https://hub.docker.com/r/pipingspace/urm-api) and [worker](https://hub.docker.com/r/pipingspace/urm-worker). For a fresh install from that checkout:

```sh
sh install.sh --auth local --no-start
version=$(git describe --tags --exact-match HEAD) && export URM_API_IMAGE="pipingspace/urm-api:${version#v}" URM_WORKER_IMAGE="pipingspace/urm-worker:${version#v}"
docker compose --env-file deploy/compose/.env -f deploy/compose/docker-compose.yml up -d --no-build
```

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
| `deploy/compose` | Self-contained Compose stack (`postgres:19-trixie`, `temporalio/auto-setup`, `api`, `worker`, plus optional `ops` and `harness` profiles). |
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

Windows AD account creation requires ADWS and Kerberos. OpenLDAP group membership is read-only by default; writing it requires explicit transactional opt-in (`openldap_transactional_memberships`), `allow_writes`, explicit user and group parent DNs, LDAPS or STARTTLS, RFC 5805 transactions, UUID/CSN assertions, the `memberOf` overlay and readback. Only eligible groups with verified mirrors are writable. For Keycloak, enable membership sync and reserve the managed groups for URM. See [provider requirements](docs/en/providers.md) before enabling writes. Keep the synthetic `harness` separate from organizational directories.

## Development

Run `make help` for targets (`make api-verify`, `make web-verify`, `make worker-verify`, `make openapi-verify`, `make ci-verify`). See [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md), and [CHANGELOG.md](CHANGELOG.md).

## License

URM's own code is [MIT-licensed](LICENSE); third-party notices live in [`docs/third-party-notices/`](docs/third-party-notices/README.md).
