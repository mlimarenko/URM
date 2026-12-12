<p align="center">
  <img src="./apps/api/crates/urm-api/src/settings/branding.svg" width="88" height="88" alt="URM">
</p>
<h1 align="center">URM: User Resources Manager</h1>
<p align="center">Automate onboarding, access approvals and offboarding across the systems you already use.</p>

<p align="center">
  <a href="https://github.com/mlimarenko/URM"><img src="https://img.shields.io/github/stars/mlimarenko/URM?style=flat-square&amp;logo=github&amp;color=e3a008" alt="GitHub stars"></a>
  <a href="https://github.com/mlimarenko/URM/releases"><img src="https://img.shields.io/github/v/release/mlimarenko/URM?style=flat-square&amp;logo=github&amp;color=16855b" alt="Latest release"></a>
  <a href="https://github.com/mlimarenko/URM/issues"><img src="https://img.shields.io/github/issues/mlimarenko/URM?style=flat-square&amp;logo=github&amp;color=3178c6" alt="Open issues"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-MIT-7654c4?style=flat-square" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="./docs/en/providers.md"><img src="https://img.shields.io/badge/LDAP-Keycloak-385a92?style=flat-square&amp;logo=keycloak&amp;logoColor=white" alt="LDAP and Keycloak connectors"></a>
  <a href="./apps/api/Cargo.toml"><img src="https://img.shields.io/badge/API-Rust-b84f2b?style=flat-square&amp;logo=rust" alt="Rust API"></a>
  <a href="./apps/worker/README.md"><img src="https://img.shields.io/badge/Python-Temporal-236fa1?style=flat-square&amp;logo=python&amp;logoColor=white" alt="Python worker on Temporal"></a>
  <a href="./apps/web/package.json"><img src="https://img.shields.io/badge/React-TypeScript-087e97?style=flat-square&amp;logo=react" alt="React and TypeScript"></a>
  <a href="./docs/en/installation.md"><img src="https://img.shields.io/badge/Docker-Compose-1769aa?style=flat-square&amp;logo=docker&amp;logoColor=white" alt="Install with Docker Compose"></a>
</p>

<p align="center">
  <a href="docs/en/README.md">English docs</a> · <a href="docs/ru/README.md">Документация на русском</a>
</p>

When a new teammate joins, one request can create a directory account, add it
to a group, set up a mailbox and notify the manager. URM records each decision
and shows which step needs attention. Your directories and services still own
the accounts.

- Start with the [onboarding workflow](templates/onboarding.json) or edit a graph in the portal.
- [Grant access for a fixed period](docs/en/access.md), review renewals and track revocation.
- [Connect a provider](docs/en/providers.md) or [write a Python connector](docs/en/connectors.md).

## 🚀 Quick start

Use a fresh checkout, Bash or zsh, Docker Engine with Compose v2, Python 3 and
Make. Compose builds both application images from this repository.

> **Existing installation?** This quick start requires an empty URM database
> and fresh workflow state. It cannot upgrade an earlier database schema in
> place. Read the [upgrade and recovery instructions](docs/en/releases.md#fresh-database-baseline)
> before starting the API or worker.

```bash
git clone https://github.com/mlimarenko/URM.git
cd URM
make compose-env
export URM_LOCAL_ADMIN_USERNAME=operator
printf 'Local administrator password (16–256 bytes): '; IFS= read -rs URM_LOCAL_ADMIN_PASSWORD; printf '\n'
export URM_LOCAL_ADMIN_PASSWORD
docker compose --env-file deploy/compose/.env -f deploy/compose/docker-compose.yml build api worker
make harness-up
docker compose --env-file deploy/compose/.env -f deploy/compose/docker-compose.yml --profile harness up -d --wait api worker
```

Open `http://localhost:8080` and choose local sign-in with the credentials you
just configured. Keep both variables available when recreating the API container.

The harness contains synthetic accounts and external services for an isolated
demonstration. It is not an organizational deployment. Preserve the generated
private environment file and encryption keys. Read the
[installation guide](docs/en/installation.md) /
[инструкцию установки](docs/ru/installation.md) before connecting real systems.

## 🧩 What you get

| Part | What it does |
| --- | --- |
| Portal | Request, approve and review access in one place |
| Workflow editor | Build the access graph with steps, decisions and forms |
| Rust API | Owns Postgres state, RBAC and OpenAPI, and serves the SPA |
| Python worker | Executes graph steps and trusted connector plugins on Temporal |
| Connector SDK | Packages provider operations with explicit preconditions |
| Audit trail | Records access changes, reads and workflow decisions |

## 🏗 Architecture

| Path | Contents |
| --- | --- |
| `apps/api` | Rust: control plane, sole owner of Postgres, serves the SPA |
| `apps/web` | React 19 + Vite + TypeScript: portal and workflow editor |
| `apps/worker` | Python 3.13 + uv: graph runtime and plugin actions |
| `deploy/compose` | Local stack: Postgres, Temporal, API and worker; `ops` and `harness` profiles |
| `docs/{ru,en}` | Guides, contracts and architecture decisions |
| `templates` | Shared workflow catalog and opt-in examples |

Only the worker calls connected providers, through plugins. It reads secrets
and records step history through the internal API, never directly in Postgres.

## 📚 Documentation

| Topic | English | Русский |
| --- | --- | --- |
| Install and upgrade | [Installation](docs/en/installation.md) | [Установка](docs/ru/installation.md) |
| Components and domain model | [Architecture](docs/en/architecture.md) | [Архитектура](docs/ru/architecture.md) |
| Write and install a connector | [Connector SDK](docs/en/connectors.md) | [SDK коннекторов](docs/ru/connectors.md) |
| Live resources and managed operations | [Resources](docs/en/resources.md) | [Ресурсы](docs/ru/resources.md) |
| Built-in integrations and limitations | [Providers](docs/en/providers.md) | [Провайдеры](docs/ru/providers.md) |
| Graphs and durable execution | [Workflows](docs/en/workflows.md) | [Процессы](docs/ru/workflows.md) |
| Launch and step forms | [Forms](docs/en/forms.md) | [Формы](docs/ru/forms.md) |
| Grant, adopt, renew and revoke | [Access](docs/en/access.md) | [Доступы](docs/ru/access.md) |
| Monitoring and retention | [Operations](docs/en/operations.md) | [Эксплуатация](docs/ru/operations.md) |
| Authentication and secrets | [Security](docs/en/security.md) | [Безопасность](docs/ru/security.md) |
| Change and test the product | [Development](docs/en/development.md) | [Разработка](docs/ru/development.md) |
| Source snapshots and versions | [Releases](docs/en/releases.md) | [Выпуски](docs/ru/releases.md) |
| ADWS protocol contract | [ADWS](docs/en/adws.md) | [ADWS](docs/ru/adws.md) |

## ⚠️ Provider boundaries

Directory capabilities differ. Windows AD managed creation uses ADWS/Kerberos;
some AD writes require explicit non-atomic observed-write opt-in. OpenLDAP does
not support managed group creation, group deletion or membership writes.
Connecting a source or running a dry run does not prove that an external write
is available or will succeed. Read the provider's conditions before designing
a workflow.

## 🛠 Development

Start with the relevant target in `make help`; `make verify` runs the full local
set. See [CONTRIBUTING.md](CONTRIBUTING.md) for development and
[SECURITY.md](SECURITY.md) for sensitive reports. Changes and releases are listed
in [CHANGELOG.md](CHANGELOG.md).

## 📄 License

URM's own code is [MIT-licensed](LICENSE). Third-party components retain their
[license notices](docs/third-party-notices/README.md). Public source and releases
are available at [github.com/mlimarenko/URM](https://github.com/mlimarenko/URM).
