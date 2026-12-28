[Docs](README.md) · [Русский](../ru/access.md)

# Access registry and membership

## Grant several memberships to one person

For an existing Keycloak user, first [configure sync and dedicated groups](providers.md#keycloak). Choose the account in the intended realm. The operator does not need source administration rights for this flow. Direct `keycloak.*` actions require `sources.manage`, `runs.start` and `access.manage` and do not replace registry grants.

1. In People, open the person, verify their name and source, then choose **Grant access**.
2. If multiple accounts are available, choose the account and select groups. Switch accounts to add groups from another system without losing the selection. Check the source and account for each row.
3. Access lasts until revoked by default. For temporary access, expand **Access duration** and choose a date for the selected groups.
4. Choose **Review selection**. Use **Edit selection** to change rows, then confirm the entire selection once.

Each account and group pair is checked independently and starts the published `access-grant` process. A rejection does not undo other requests. **Run request accepted** means queued. Check Runs and the person's access for the outcome. If a response was lost, check the group and run log before resubmitting anything.

This flow requires `people.read`, `access.read`, `runs.start` and `access.manage`. Viewing runs requires `runs.read`. Do not grant `sources.manage` just to assign groups.

An administrator delegates two scopes in the same source: `group` / `grant` for specific groups and `user` / `access.grant` for specific accounts. Select objects rather than a whole collection in both cases. Configure each additional source separately. If only two of three groups are allowed, URM submits those two requests and identifies the rejected group. This does not authorize revocation, adoption or source configuration.

For existing access, set an expiry or revoke access from the group row. Check the person, account and group before confirming. You do not need to grant access again.

For retirement (archival), first run a published revocation or managed offboarding process and wait for removal. Check for pending operations or unconfirmed effects, then choose **Retire** from the person's menu. Retirement does not replace revocation.

Expiry is optional in `access-grant`, `access-adopt`, `onboarding` and `keycloak-onboarding`. Adoption requires consent to future revocation. Accepted requests retain their original revision.

## Bulk actions

In **People**, select the recipients and choose **Grant access**. Pick a source and group. If a person has several accounts in that source, choose the intended one. Review the recipients and shared expiry before submitting.

In the access list, select groups and choose **Set expiry** or **Revoke access**. The header checkbox selects only eligible rows on the current page. Changing pages or filters clears the selection. Check each result before retrying individual requests. Do not resubmit the whole batch.

## Reading the registry

`GET /api/access` is the access registry: a computed projection of observed
directory memberships and URM access grants. It is not a third assignment
table. Reading requires `access.read`.

`GET /api/access` only reads data. Row actions launch published processes
that check the operator's current permissions. You can set a future expiry for
indefinite access or extend an existing expiry.

```json
{
  "person_id": "0e6f1d0e-3a4b-4c1d-9f2e-7a8b9c0d1e2f",
  "source_id": "1b2c3d4e-5f60-4718-9a2b-3c4d5e6f7081",
  "q": "ivanov",
  "view": "attention",
  "limit": 50,
  "offset": 0
}
```

Registry parameters are `person_id`, `source_id`, `q` (up to 200 characters),
`view`, `limit` (1 to 100) and `offset` (0 to 10000). Search covers names and
external identifiers of people, accounts, systems and groups. The list and count
come from one database snapshot; `sources` lists available source filters
without exposing their configuration.

| `view` | Content |
| --- | --- |
| `all` | Observed memberships, unrevoked grants and unfinished deletions |
| `approaching` | Grants inside a notice window |
| `attention` | Conflicts, errors, expiry, missing account, unconfirmed ownership or writes after the snapshot |
| `history` | Each revoked or expired grant separately |

## Reading an access row

One `account_id + group_id` pair is one row. An observed membership without a
grant has `grant: null`; its expiry is unknown and URM must not delete it. Inside
a grant, `expires_at: null` means indefinite access, not an unknown expiry.

`observed` describes the last synchronization. `observed_at` is the time of the
last accepted full membership snapshot of the source; a change to an account,
group or source setting does not move it. Before the first such snapshot the
date is unknown, and completing a write does not prove a new external snapshot.

`management_available` is decided by the server from write permission, valid
configuration and typed managed descriptors for grant and revoke, plus the
observed membership model of that group. A saved `source.capabilities` value or
a trial write does not authorize anything. Management is unavailable for a
missing account or a retired person. The same flag appears on the account in a
person card. It describes the source, not the current operator.

`POST /api/access/eligibility` checks a chosen action and exact targets through
the same admission policy as a process. It returns `eligible` and a safe refusal
reason, and accepts no command. Payloads:

| Action | Fields |
| --- | --- |
| `grant`, `adopt` | `person_id`, `account_id`, `group_id` |
| `renew` | `person_id`, `grant_id` |
| `revoke` | `person_id`, `scope` (`grant` or `person`), `grant_id` only for `grant` |

A group is both the target and the membership destination; the account is the
single `ReferencedAccount`. Repeating the same group as a separate destination
is not required. The process repeats the check before writing.

## Process actions

These are ordinary `schema_version: 1` graph actions, not a new node type or a
second engine. The process form and conditions decide the inputs.

| Action | Required inputs |
| --- | --- |
| `access.grant` | `person_id`, `account_id`, `group_id`, `expires_at` (timestamp or null), `notice_policy` |
| `access.adopt` | The same inputs plus `accept_management: true` |
| `access.renew` | `person_id`, `grant_id`, `expires_at`, a complete `notice_policy` |
| `access.revoke` | `person_id` and `grant_id` with `scope: "grant"`, or `scope: "person"` without `grant_id` |

Identifiers are registry UUIDs and expiry is RFC3339. Targets and expiry may be
bound to form fields, variables and preceding step outputs. Unknown fields are
rejected. An indefinite grant requires an empty external-mail policy. There is
no automatic inverse action: recovery is an explicit later step, not an implicit
undo of accepted management.

`access.grant` is refused over already observed membership; such a relationship
is taken under management with `access.adopt` and an explicit operator consent
to future revocation. Adoption performs no directory add. Both require available
management. A repeat grant or adoption while a previous removal is unfinished
returns `409`; the pair check is serialized by a transaction lock. Unavailable
management returns `422` and never a plausible success.

Admission of a run that contains access actions, including published subflow
descendants, requires `runs.start` and `access.manage`. The internal
`POST /internal/runs/{temporal_run_id}/access-actions` endpoint receives only
the step, attempt, pinned action and computed inputs; the API derives the
initiator and permissions from the immutable request and current state. It
checks request, run, step, attempt, execution phase and absence of dry run or
cancellation before accepting a command, and re-checks authorization before a
new external write.

Adoption and renewal never add membership. A revoke may finish a grant while
keeping the membership when ownership is unknown or another grant for the same
pair is still active; the result says so and does not promise directory
removal.

The `access-remove-observed` preset requires an explicit confirmation of taking
management and removing the given membership. It performs `access.adopt`, then
passes `steps.adopt_access.output.grant.id` to `access.revoke`. A refusal or
unconfirmed adoption does not start the revoke. A failed revoke keeps the
adoption result in the ledger; the process neither repeats adoption nor grants
access back as compensation.

## Account resolution

`access.resolve_account` connects account creation and assignment in one run.
Its input is a discriminated `selector` with an explicit `kind`; there is no
alias for the old shape and no DN or login heuristic.

```json
{ "selector": { "kind": "external", "source_id": "1b2c3d4e-5f60-4718-9a2b-3c4d5e6f7081", "external_id": "8f14e45f-ceea-4d7a-9b0e-0b0b7b7f9e01" } }
```

```json
{ "selector": { "kind": "registry", "account_id": "0e6f1d0e-3a4b-4c1d-9f2e-7a8b9c0d1e2f", "person_id": "6d5c4b3a-2f1e-4d3c-8b9a-0f1e2d3c4b5a", "source_id": "1b2c3d4e-5f60-4718-9a2b-3c4d5e6f7081" } }
```

`external` names a configured source and the account's immutable `external_id`
in canonical UUID form. It requires the current `sources.manage`, like an
ordinary source synchronization request. If the account is not yet in the
registry, the worker reads a snapshot through the same mechanism as a planned
sync and pushes it to the single `sync/people` intake.

`registry` reads the accepted registry instead and requires `people.read`; it
neither starts a sync nor calls a provider. Its `source_id` is a configured
source constraint, not a value inferred from an id or name: the account must
match `account_id`, `person_id` and `source_id` at once, and must be present
and not retired. A mismatch is a hard refusal, not a reason to synchronize.
Both selector kinds also require `runs.start` and `access.manage`. When the
admission gate cannot prove the selector kind statically, it requires both
`people.read` and `sources.manage`; the materialized selector is re-checked at
execution.

The API returns the existing `person_id`, `account_id`, `source_id` and the
canonical `external_id`. The resolver does not create a person, compute a match
by itself or invent an id. Repeating with different inputs or a swapped source
conflicts.

## Account identity

For LDAP, `external_id` is AD `objectGUID` or OpenLDAP `entryUUID`. A DN is
stored separately as `locator_dn`: renaming does not change identity, and a new
record at an old DN does not inherit the old record's grants. Every account and
group has a nonblank, immutable `external_id` unique within its source and
entity kind. LDAP snapshots must supply canonical UUIDs. Absent or retired
records keep their identity and history, but cannot be selected for new writes.

An internal directory snapshot must explicitly contain the `accounts`, `groups`
and `memberships` arrays, including empty ones. A missing field is not an empty
full snapshot and must not change the registry or memberships. Every
`memberships` pair must reference an account and a group from the same two
arrays; presence in an older snapshot does not prove current presence.

## Results and expiry management

Within a run, a successful `access.grant`, `access.adopt` or `access.renew`
returns `command_id`, `action`, `command_state: "complete"` and one `grant`.
`grant.id` can be bound directly by the next step. An incomplete effect,
inconsistent identity, pending write or unexpected result count stops the step
with `AccessEffectUncertain`. `access.revoke` returns an aggregate result
because `scope: "person"` may affect several grants.

The grant receipt carries `state`, `apply_state`, `ownership`, `expires_at`,
`applied_at`, `revoked_at`, `membership_removed_at`, `write_in_flight`,
`required_write`, `effect_state` and `reason_code`. `effect_state` is `pending`,
`complete`, `failed` or `uncertain`; `ownership` is `urm`, `adopted` or
`unknown`.

Expiry and removal run from the `urm.grant-lifecycle` schedule: apply pending
grants, prepare due notices, revoke expired grants, remove memberships of
revoked grants. The schedule is created when the worker starts and the internal
token is configured, before any source exists; an empty installation simply has
no work. The interval is one hour. There is no instantaneous expiry guarantee:
an access that expires just after a tick is processed on the next one.

Notice preparation is auxiliary and cannot block expiry cleanup. Membership
removal uses a fresh claim and the provider's private membership writer; a
failure on one grant does not cancel the rest.

## Notice policy

The author configures a literal `notice_policy.stages` on the grant or renewal
action. It is frozen in the process snapshot and cannot be replaced by a launch
form answer. Intervals are stored as whole seconds, and stage ids survive
editing and reordering. The built-in renewal uses `"notice_policy": "retain"` to keep current notifications. To replace them, supply the complete policy:
`{"stages": []}` disables external mail, and a missing key does not inherit an
older setting.

A policy holds at most 20 stages. Each stage has an `id`, a `timing`, a
`source_id`, `recipients`, `subject` and `body`:

```json
{
  "stages": [
    {
      "id": "week-before",
      "timing": { "kind": "before_expiry", "offset_seconds": 604800 },
      "source_id": "3c4d5e6f-7081-4a2b-8c9d-0e1f2a3b4c5d",
      "recipients": { "kind": "holder" },
      "subject": "Access expires soon",
      "body": "{person_display_name}, access to {group_external_id} ends on {expiry}."
    }
  ]
}
```

- `timing.kind` is `before_expiry` with `offset_seconds` from 0 to 315,360,000,
  or `expired`.
- `recipients.kind` is `holder`, `manager` or `addresses` with 1 to 100 unique
  plain mailboxes.
- `source_id` must reference a `notify.smtp` source.
- `subject` is 1 to 160 characters and `body` at most 4000; both are plain text.
  The only placeholders are `{person_display_name}`, `{group_external_id}`,
  `{expiry}` and `{days}`; any other brace text is refused.
- An indefinite grant (`expires_at: null`) requires an empty policy.

`GET /api/people/{id}/grants/{grant_id}/notices` requires `access.read` and
shows the result per recipient. The page holds up to 2000 marks, newest window
first; `after` with the last page `id` opens the archived tail. `sent` means
SMTP accepted the recipient, not that the message was read. `uncertain` is an
unknown external outcome, and `recorded` is a historical mark without delivery
proof. A confirmation for one recipient does not hide a refusal or an unknown
outcome for another. A stored policy and observed membership do not by
themselves prove that mail was sent.

## Ownership

`ownership` decides who may remove a membership; it says nothing about the
account or group:

| Value | Basis |
| --- | --- |
| `urm` | The add action proved it created exactly this membership |
| `adopted` | An operator explicitly accepted management of an observed membership |
| `unknown` | No proof of creation or accepted management |

The worker reports `owned` in `apply-result`. An already existing membership
does not become URM property, and an invalid action response is an error.
Repeating "nothing changed" does not erase proof of creation. Removal is not
selected while another unrevoked grant exists for the same pair.

The pending list is only a candidate list. Before an external effect the worker
obtains a one-shot `POST /internal/grants/{id}/write-claim` with an
`operation_id` and `kind: apply|remove`. Only the winning attempt receives the
current coordinates; a repeated claim, including with the same id, does not
authorize another directory call. Both result reports require the issued
operation id.

A claim does not expire and is not released automatically on error,
cancellation or a lost response. `write_in_flight` shows an unconfirmed
operation and blocks new grants and adoptions even after the grant is revoked.
This is a deliberate refusal to retry an uncertain LDAP effect automatically:
a cancelled thread may still change the directory. Recovery needs a stop of the
old worker processes, a source inspection and an operator decision. There is no
automatic unlock and no "retry" button. A negative acknowledgement for an
adopted record leaves the result `uncertain` and keeps the claim; a later
positive acknowledgement for the same operation completes it. A confirmed
result is never rewritten by later acknowledgements.

## Receipts and replayed commands

An accepted `ProviderReceipt` is stored once in `access_grant` and is not
changed by renewal or replay. Before a new effect the API checks the original
receipt, the current target identity and the pinned provider. Independent
removal of proved membership does not depend on the initiator's remaining
permissions. A positive removal result applies only to the grant whose claim was
obtained; neighbouring grants are not marked removed merely because the account
and group match. Historical grants without a receipt stay visible but never
receive new effects or positive confirmations, and no receipt is reconstructed
for them.

A command is unique by the server-side step identity. A repeat with the same
normalized inputs returns the earlier result without a second grant, renewal or
window; different inputs conflict. Old records never acquire an invented run.

For a fresh command only, after identity checks and locks, the API may return
`access_admission_rejected` with the run, step, attempt and action identity after
rolling back the refusal. The worker accepts that marker only when it matches
the submission and finishes the step without calling the writer. The marker
means this command was not accepted; it is not proof about the directory.
Conflicts with an existing command, database errors, lost or malformed replies
and failures after acceptance give no such proof and remain undetermined.

## Account deletion and person archive

Removing a membership and deleting an account are separate operations with
separate guards. `directory.delete_object` targets an account, group or empty
OU by immutable UUID and exact version. Admission requires no active grants,
membership obligations, unfinished apply/remove operations or unknown effect
outcomes on the target. In the other direction, no new grant, adoption, renewal
or membership effect starts while the target has a durable destructive intent
in `resource_operation` (`planned`, `queued` or `running`) or an unknown
outcome. The check reads the stored intent, not a directory snapshot; an
unreadable record closes admission. A completed deletion leaves a terminal
registry record: UUID, person link and history remain, and a stale snapshot
does not revive it.

A person archive is refused while unrevoked grants, unfinished directory
operations or URM-owned memberships remain. An offboarding mark does not
substitute for revoking access: the configured process must run
`access.revoke`, including `scope: "person"`, before archiving. Older
offboarding requests check this condition by reading only; there is no internal
self-service `revoke-grants` path. Unrelated mailbox disabling is unchanged.

## Directory dialect limits

OpenLDAP reads memberships from a union of `groupOfNames` and `posixGroup`; AD
reads the `group` class with ranged `member` reads. `directory_group.attributes`
stores the observed model: `membership_support`, `object_classes`, allowed DNs
in `members` and POSIX provenance in `posix_members`. Observed `member_dn` alone
never permits a write.

OpenLDAP membership writes are off by default. Enabling them requires
`openldap_transactional_memberships: true`, `allow_writes: true`, explicit
non-empty `user_parent_dn` and `group_parent_dn`, and `mode` `ldaps` or
`starttls` (`plain` is refused). The server must provide RFC 5805 transactions,
the assertion control and the `memberOf` overlay. A write asserts the immutable
`entryUUID` and `entryCSN` of the group and participant, runs one transaction,
and proves success only by reading back the same immutable identities and the
membership. The transaction includes an empty asserted `Modify`; its operational
metadata changes (`entryCSN`, `modifiersName`, `modifyTimestamp`) are
intentional even when no user-visible attribute is edited.

Eligible groups are `groupOfNames` and dual `posixGroup` + `extensibleObject`
groups whose `member` and `memberUid` mirrors are verified consistent. Pure
POSIX groups (`memberUid` only), mixed models, unknown models and mismatched
mirrors stay read-only and return `unsupported`. Removal never clears or changes
a primary GID (`gidNumber`): membership implied only by the primary GID is not
removed, and both mirrors are updated together or not at all. An `unsupported`
result is a refusal, not a successful no-op, and proves neither grant nor
removal. Synchronization and viewing remain available.

Existing observed membership is not added again: `access.grant` is refused and
`access.adopt` with explicit consent is required before URM manages or removes
it.

For AD, the writer addresses the group and the participant value by GUID, after
a fresh claim with immutable `member_ref` and `group_ref`; DN is not a claim
target. This is not a multi-object CAS promise. `posix_member_uid`, `mixed`,
`unsupported`, a missing model or an unknown model block management, and POSIX
or mixed groups stay read-only. Writing `memberUid` and changing a primary GID
are not implemented for AD. Managed profile operations accept only declared
profile fields, never `member`, `memberUid`, `gidNumber` or `objectClass`.

Dialect capabilities and ADWS details are in [providers](providers.md) and
[ADWS and directory writes](adws.md).

## Limits

Unknown ownership never authorizes automatic removal of external membership.
Taking observed membership under management needs an explicit operator action;
an expiry value in a record is not enough to promise automatic revocation.

The API and worker ship as a matching pair. A clean installation imports no old
access jobs or data, and recovery needs a consistent image pair and a backup.

If an external effect happened but the acknowledgement never reached the API, a
repeated add may report no change. URM then leaves ownership unconfirmed instead
of claiming the external membership; the grant needs operator review and must
not be counted as successfully managed by expiry.

The registry shows memberships, not computed application roles or transitive
rights. A grant's expiry and safe scheduled revocation do not depend on a
process still running or on mail succeeding. Terminal process messages and
expiry notices are different events: the first belong to a run, the second to a
pinned grant window. Editing a draft rewrites neither.
