[Documentation](README.md) · [Русский](../ru/installation.md)

# Installation and upgrades

## Try URM locally

Install Git, Docker Engine with Compose v2, and Python 3. From a repository checkout you can either use the root installer:

```sh
sh install.sh --auth local
# or external OIDC / PKCE:
sh install.sh --auth oidc --oidc-issuer https://idp.example.com/realms/main --oidc-client-id urm --public-url https://urm.example.com
# or the full synthetic sandbox (Keycloak, Samba AD, OpenLDAP, Stalwart, Mailpit):
sh install.sh --auth harness
```

Or run Docker Compose manually in Bash or zsh:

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

Open `http://localhost:8080` and choose local sign-in using the administrator
credentials you just configured. The password prompt does not echo its value.
Keep both environment variables available when recreating the API container;
changing or removing them changes the local administrator configuration.
The `harness` profile provides test directories,
Keycloak, mail services and synthetic accounts. Their definitions are in
[`directory-seed.json`](../../deploy/compose/harness/directory-seed.json) and
[`realm-urm.json`](../../deploy/compose/harness/keycloak/realm-urm.json).
This is an isolated demonstration, not an organization's deployment configuration.
Its Samba AD does not replace connector verification against Windows Server AD.

The default harness OIDC issuer uses the internal Docker hostname `keycloak`.
The local sign-in above avoids requiring that name in the host browser.
To test browser SSO instead, configure an issuer URL reachable under the same
identity from both the browser and API; a container-only service name is not
sufficient.

`make compose-env` creates `deploy/compose/.env` with mode `0600`. It refuses to
replace an existing file or symlink. Back up this configuration securely: it
contains the key used to encrypt stored secrets.
For another location, set `URM_COMPOSE_ENV_FILE=/absolute/private/urm.env`
for every Make command and use the same path with `docker compose --env-file`.

## Deploy for an organization

Do not connect demonstration directories to operational workflows. Without
`harness`, Compose starts Postgres, Temporal, the API and the worker. Configure
your IdP and these settings in the private environment file:

| Variable | Purpose |
| --- | --- |
| `URM_OIDC_ISSUER` | OIDC issuer reachable by the API and browser |
| `URM_OIDC_CLIENT_ID`, `URM_OIDC_CLIENT_SECRET` | Registered client (omit secret for PKCE public clients) |
| `URM_OIDC_REDIRECT_URI` | External URL ending in `/api/auth/callback` |
| `URM_OIDC_SCOPES`, `URM_OIDC_GROUPS_CLAIM`, `URM_OIDC_DISPLAY_NAME_CLAIM` | Custom OIDC scopes and nested dotted claim paths |
| `URM_BOOTSTRAP_ADMIN_GROUP` | Verified group for initial administration |
| `URM_TRUSTED_PROXY_CIDRS` | Comma-separated proxy IPs/CIDRs trusted for `X-Forwarded-*` headers |
| `URM_API_DB_MAX_CONNECTIONS` | Postgres connection pool cap (`1..=200`, default `10`) |
| `URM_WORKER_WORKFLOW_CONCURRENCY`, `..._ACTIVITY_CONCURRENCY`, `..._SYNC_CONCURRENCY` | Temporal workflow/activity/sync worker concurrency |
| `URM_WORKER_TEMPORAL_TLS_CA`, `..._CERT`, `..._KEY` | Optional TLS/mTLS PEM paths for Temporal gRPC |
| `URM_SESSION_COOKIE_SECURE` | `true` when the browser uses HTTPS |
| `URM_API_IMAGE`, `URM_WORKER_IMAGE` | Matching image pair |
| `API_HOST_PORT` | Published API port, default `8080` |

Additional keys are listed in
[`.env.example`](../../deploy/compose/.env.example). Do not replace the generated
file with that list of empty values. Compose passes blank OIDC pass-through
values when unused so local-only (`URM_LOCAL_ADMIN_USERNAME`,
`URM_LOCAL_ADMIN_PASSWORD`), external OIDC/PKCE, and `--profile harness` modes
all work without editing the Compose file.

```bash
docker compose --env-file deploy/compose/.env -f deploy/compose/docker-compose.yml --profile ops up -d --wait
curl --fail http://localhost:8080/readyz
curl --fail http://localhost:8080/version
```

The `ops` profile adds Temporal UI. Restrict administrative ports, put the API
behind HTTPS and keep the internal worker HTTP API private. Review the ports
published by Compose: demonstration defaults are not a deployment network policy.

After signing in, create secrets and sources, probe connectivity and request
synchronization. External writes additionally require provider capabilities,
source configuration and operator authority. See
[providers](providers.md), [access](access.md) and [security](security.md).

## Upgrade and restore

1. Take a consistent backup of Postgres, Temporal data and installation keys.
   Test restoration on a separate installation.
2. Review the version changes and test migrations on a data copy. The API runs
   embedded SQLx migrations before listening. Do not edit applied migrations or
   their checksums.
3. For incompatible changes, stop accepting operations and settle outstanding
   external writes, compensations and unknown outcomes. Stopping a worker does
   not pause Temporal schedules.
4. Upgrade the API and worker as a matching pair. Preserve `URM_MASTER_KEY_V1`
   and all other key versions still in use.
5. Check `/readyz`, `/version`, authentication, secret decryption, sources,
   pending runs and access-revocation obligations.

An old image against a newer database schema is not a verified rollback.
Restoration must preserve execution pins, grant ownership and external-effect
history. Do not erase unknown outcomes or blindly repeat writes.

### PostgreSQL 19

The supplied Compose stack runs `postgres:19-trixie`. PostgreSQL major versions
use incompatible data directories, and PostgreSQL 18 and later keep the cluster
under a versioned directory inside `/var/lib/postgresql`. An existing
PostgreSQL 18 `postgres-data` volume is therefore not a PostgreSQL 19 cluster:
the official image detects the old directory and exits instead of silently
initializing an empty database.

Migrate an existing installation explicitly before switching the image to
PostgreSQL 19. Preserve the URM database, both Temporal databases
(`temporal` and `temporal_visibility`) and their roles; verify the migration on
a copy and migrate all three databases into a PostgreSQL 19 volume. Keep the
old volume until the migrated data and Temporal histories are verified. Do not
delete or replace `postgres-data`, run `docker compose down -v` or
`make harness-reset`, or accept an empty database as an upgrade. These actions
are destructive and are not upgrade paths.

`make harness-down` preserves volumes. `make harness-reset` deletes volumes for
the selected local Compose project and recreates synthetic data; it is not an
upgrade or recovery command for an existing URM installation.

Profile and test-environment details:
[`deploy/compose/README.md`](../../deploy/compose/README.md).
