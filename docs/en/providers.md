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

For AD groups, use [Grant access on a person](access.md). This requires a
synced account and a writable group. OpenLDAP membership writes are off by
default; enabling them requires `openldap_transactional_memberships`,
`allow_writes`, explicit `user_parent_dn` and `group_parent_dn`, LDAPS or
STARTTLS, RFC 5805 transactions, UUID/CSN assertions, the `memberOf` overlay
and readback. Only `groupOfNames` and verified dual-mirror `posixGroup` +
`extensibleObject` groups are writable; pure POSIX, mixed and unsupported
groups stay read-only. Existing observed membership requires explicit
adoption. See [directory dialect limits](access.md). Do not substitute direct
LDAP writes.

## Keycloak

### Granting access from a person’s card

Enable `sync_memberships` on the source. The service account needs full visibility of users, groups and direct memberships in the realm. To grant access, enable `allow_writes` and list the UUIDs of dedicated groups in `managed_group_ids`. Sync the source and verify the existing user in People.

A manual sync request does not start an import while sync is disabled. Service accounts and usernames starting with `service-account-` are excluded from People.

Only list groups whose memberships are managed exclusively by the URM registry. Keycloak returns the same response for a new membership and an existing one. If other writers can change the same groups, leave them off the list. Revoke active managed grants before removing a group from the list.

Delegate specific groups and accounts to the operator as described in [Grant access](access.md). The operator selects groups by name, optionally sets a shared expiry and confirms once. Direct Keycloak administration requires separate permissions. Do not use direct join or leave operations for dedicated groups.

### Onboarding and offboarding

- **Onboarding** (`keycloak-onboarding`). Choose a synced Keycloak source and enter a new username, email, first name and last name. Select one or two managed groups by name from the same source; changing the source clears the selection. For temporary access, set a shared expiry. URM creates a disabled account, resolves it in the registry by the ID returned by Keycloak and grants access through `access.grant`. Only after the grants succeed does URM enable the account. The process does not set a password.
- **Offboarding** (`keycloak-offboarding`). Sync the source with `sync_memberships` enabled, open the person's card and choose **Start a process**. Select or confirm the person, account and Keycloak source. Check the person, login and source before confirming. No group IDs are needed.

URM disables the selected account, ends its sessions and uses `access.revoke` to revoke **all managed grants for this person across all sources**, including onboarding grants. Roles and direct memberships outside the registry remain intact, including direct memberships from earlier onboarding revisions. Use `keycloak-group-membership` and `keycloak-realm-role` separately for unmanaged groups and roles.

Both processes require `allow_writes`, `sync_memberships`, `runs.start`, `access.manage` and `sources.manage`. For onboarding, authorize user creation, the chosen group grants and `user/access.grant` on this source's user collection: the new user ID is not known in advance. Offboarding requires `people.read` and revocation permissions for each group and referenced account. In History (`people.read`, `access.read`; `audit.read` for Events), check for confirmed membership removal, not just the revocation request time.

If a step fails, earlier changes remain in place. Check Runs and the account in Keycloak before continuing. Do not repeat onboarding for an account that already exists.

In Processes, search for `keycloak-group-membership` or `keycloak-realm-role`.
Choose the source, username and group ID or role name. Check the resolved user
ID and requested action before confirming. This changes direct Keycloak
membership, not a time-bound AD group assignment.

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
