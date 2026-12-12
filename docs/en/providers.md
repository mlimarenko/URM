[Docs](README.md) · [Русский](../ru/providers.md)

# Providers

The worker calls external systems through installed plugins. The API stores
source configuration and secret references; configuring a source does not grant
permission to write. Processes run as graphs, and their actions must be registered
by installed plugins. Secrets are resolved by the worker, not embedded in graphs.

## Installed catalog

The worker's production dependencies include these source providers:

| Kind | Scope |
| --- | --- |
| `directory.ldap` | AD and OpenLDAP directory resources and membership; see [ADWS and directory limits](adws.md) |
| `idp.keycloak` | Keycloak administration for one realm, separate from URM OIDC login |
| `mail.stalwart` | Stalwart mail administration |
| `notify.smtp` | SMTP notifications |
| `access.github` | GitHub organization and team membership |
| `access.miro` | Miro Enterprise team membership |
| `access.google_workspace` | Google Workspace group membership |
| `access.yandex_cloud` | Yandex Cloud organization role bindings |

The production dependencies also include `urm-access` and
`urm-resource-operations`, which own shared access and resource operations.
`urm-inventory-netbox` is a dev-group example of an installable private provider,
not part of the production `--no-dev` set. The e2e and example plugins are dev
fixtures. A custom distribution must be installed in the worker and expose the
`urm.plugins` entry point; a repository directory alone is not an installed
provider.

## Access provider limits

- GitHub manages organization and team membership; it is not a generic account
  provisioning interface.
- Miro requires Enterprise, a Company Admin token and the appropriate
  organization scopes. It manages team membership of an existing organization
  member, not accounts, licenses or organization roles. `present` does not prove
  licensed or active access.
- Google Workspace requires Admin SDK Directory API, a service account with
  domain-wide delegation and a delegated administrator with the necessary
  rights. Group and member inputs use stable IDs; writes address direct
  membership, not user creation.
- Yandex Cloud uses an authorized service-account key and IAM token exchange.
  Writes address a direct organization role binding for an existing
  non-federated `userAccount`; they do not create accounts or remove inherited
  access. A role's existence does not prove permission to assign it.

Access actions observe the target relationship; no automatic undo is promised
for a grant that might have existed already. External permissions and source
write settings still apply.

## Keycloak

Create a confidential client in the target realm with service accounts enabled,
give it only the required administrative permissions, store its client secret
in URM and configure the source. HTTPS certificate verification is the default;
HTTP requires explicit `allow_insecure_http`. `allow_writes` defaults to false.

Resource operations can create users and root groups and update a user's first
and last name. Profile updates use `observed_precondition`, not CAS: another
writer can race between observation and PUT. Process actions also cover state,
password, OTP, sessions, direct groups and realm roles under their own contracts.
Resource deletion is not advertised. LDAP federation retains its own write
policy; removing a direct role or group does not remove inherited access, and
logout does not necessarily invalidate already issued access tokens.

Resource operations require explicit grants as well as URM permissions; these
do not replace the Keycloak service account's rights.
