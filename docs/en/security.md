[Documentation](README.md) · [Русский](../ru/security.md)

# Security

## Trust boundaries

Plugins are trusted code with the network and process privileges of the worker.
Operators install them into its environment or image. Manifest and content-digest
validation do not sandbox Python code. Do not install unreviewed plugins or grant
external service accounts more authority than configured operations require.

Workers have no direct access to the application Postgres database. The internal
API is protected by `URM_INTERNAL_WORKER_TOKEN` and must remain reachable only
by the trusted runtime. This token is neither a user role nor authority for
arbitrary writes: the API also validates claims, pins, ownership and current
target identity.

## Authentication and authority

The API supports OIDC and an explicitly configured local administrator. RBAC
groups come from verified authentication data; arbitrary `userinfo.groups` do
not replace a trusted IdP assertion. Settings control group-role mappings and
custom-role permissions. A provider capability does not grant an actor authority
to invoke it.

A session establishes identity, not a frozen role. IdP group changes become
visible after new verified claims; the API does not continuously poll the IdP.
Loss of the initiator's authority may fail a waiting form. Restoring authority
does not resume a run that already terminated.

Local-only mode requires every `URM_OIDC_*` variable to be absent or blank in the
API environment; a partially configured authentication method blocks startup.
OIDC supports confidential clients and public PKCE clients without
`URM_OIDC_CLIENT_SECRET`, custom scopes (`URM_OIDC_SCOPES`), dotted claim paths
(`URM_OIDC_GROUPS_CLAIM`, `URM_OIDC_DISPLAY_NAME_CLAIM`), and automatic JWKS/discovery
refresh on key rotation.
The local administrator password is 16–256 UTF-8 bytes and the username is
1–64 allowed ASCII characters. The API stores an Argon2id hash. Changing the
name or password, or removing both settings, revokes local sessions while
retaining principals for history and audit. Local login and logout use a CSRF
challenge from `GET /api/auth/csrf`. Login rate limits use the TCP peer IP unless
the peer matches `URM_TRUSTED_PROXY_CIDRS`, in which case the rightmost untrusted
`X-Forwarded-For` entry is used (and `X-Forwarded-Proto: https` enables HSTS even
when `URM_SESSION_COOKIE_SECURE` is `false`).

A managed operation needs its permission and an explicit scope grant for its
type, operation and target. Moves check the destination container separately.
Creation requires collection scope, not authority over an arbitrary existing
object. Planning and execution both enforce these checks.

API tokens are stored as digests; the original value is shown when created.
Authority is bounded by the selected permissions and the owner's current
permissions. Revocation or narrowing prevents new admission, but an already
admitted external effect may finish. Tokens do not bypass workflow approvals
or resource scope.

`POST /api/v1/mcp` accepts Bearer API tokens, not browser cookies. Tool discovery
and every call check current authority. `runs_start` uses the REST launch owner.
Access-owner commands are not exposed as arbitrary MCP provider operations.

## Secrets

- Restrict access to private environment files and backups. Do not include them
  in Git, issues, screenshots or diagnostic exports.
- Preserve the required `URM_MASTER_KEY_V*` keys: a database backup without its
  decryption key cannot recover stored secrets.
- Source configuration stores the name of an existing secret. Executable
  requests carry opaque `secret://...` references, not values.
- Resolve plugin credentials through `ActionContext.secret()`. Never put them
  in action output, resource attributes, exceptions, step names or Temporal
  history.
- A caller-selected global secret requires `secrets.manage`. Form secrets belong
  to an accepted run and undergo separate provenance checks.

Deleting a stored secret does not rotate an external password. Rotate
installation keys, service-account passwords and certificates using the
owning system's procedure while preserving decryption of existing data.

## External writes

Validate TLS and server identity. `allow_insecure_tls` disables certificate
verification and is not a routine fix for a missing trusted CA.
ADWS uses Kerberos with mutual authentication, integrity and confidentiality
checks, without NTLM fallback.

In AD, `allow_observed_writes` explicitly permits operations without an atomic
server-side precondition. Checking GUID and version before a write, then
reading back, does not eliminate a race with another writer. Workflow authors
must account for that guarantee rather than treating it as `backend_atomic`.

`effect_unknown` means an effect may have occurred. Retain the operation ID,
inspect the external system and recover state through the operation owner.
Do not repeat an action merely because its response was lost.
See the [resource contract](resources.md).

## Report a problem

Do not post secrets, personal data or reproducible access to someone else's
system in a public issue. If the repository offers private vulnerability
reporting through GitHub Security Advisories, use it. Otherwise, first ask the
maintainer for a private channel without publishing exploitation details.
For ordinary defects, provide sanitized steps, version, revision and error codes.
This documentation does not establish a guaranteed response time.
