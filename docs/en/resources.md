[Docs](README.md) · [Русский](../ru/resources.md)

# Source resources

The resource facet extends the existing provider SDK; it is not a second SDK.
Schemas and the adapter interface live in
`apps/worker/src/urm_worker/plugins/resources.py`, and a provider is discovered
through the `urm.plugins` entry point. The API stores the manifest and drives
execution, only the worker calls the external system, and the web types come
from the Rust API OpenAPI. Support for particular operations in the built-in
providers is described in [Providers](providers.md).

A descriptor confirms neither the availability of a particular source nor any
operator right. `Provider.resources = None` is the normal absence of the facet,
not a fallback to the synchronized catalog.

## Wire contract version

`ResourceProviderSpec.version` is the integer `1`; any other version is
rejected. Models are imported from `urm_worker.plugins.resources` and the base
provider from `urm_worker.plugins.Provider`.

| Symbol | Carries |
| --- | --- |
| `ResourceProviderSpec` | `version`, `probe`, `types` |
| `ResourceTypeSpec` | `name`, `title`, `identity_attribute`, `read`, `attributes`, `operations` |
| `ResourceAttributeSpec` | `name`, `value_type`, `mutation_class`, `mutable`, `nullable`, `visibility` |
| `ResourceOperationSpec` | `action`, `permission`, `target`, `effect`, `idempotency`, `guarantee`, `managed_by`, write channels, `destination` |
| `ResourceRef` | `source_id`, `resource_type`, `external_id` |
| `ResourceOperationRequest` | `target`, `operation`, `required_guarantee`, `values`, `preconditions` |
| `ResourceOperationResult` | `applied` or `unchanged`, `resource`, `changed_attributes` |
| `ResourceError` | safe code, `retryable`, `effect: not_applied` or `unknown` |

The loader and the API validate the descriptor before registration: unique
names, operation references to existing mutable attributes, and the shape of
the identity attribute. An operation names exactly one existing `@action`;
input and output schemas come from that action rather than being copied into
the resource manifest.

## Reading

A provider declares `list`, `get`, and `search`; `search` requires `list`. The
`resource_list`, `resource_get`, and `resource_probe` methods receive an
`ActionContext`, an already validated configuration, and a typed request. A
declared capability without an overridden async method is rejected by the
loader; by default the methods answer `unsupported`.

`query` is literal text of up to 512 characters, not an LDAP filter, SQL, or
DN: the adapter escapes it according to the backend. `cursor` is opaque and
bound to source/type/query, and an invalid cursor yields `invalid_cursor`
instead of the first page. `limit` is 1 to 200, defaulting to 50. An empty
successful page means an observed absence of objects, not a timeout. A live
read requires `freshness.origin = live`; the synchronization snapshot is
served separately with `origin = snapshot` and its own observation time.

HTTP reads use a ticket: `POST /api/sources/{name}/resources/read` returns 202
and `GET /api/sources/{name}/resources/reads/{id}` returns the same ticket. The
permission is `sources.manage`, and only the principal that created the ticket
can see it. Statuses are `queued`, `running`, `succeeded`, and `failed`; only
`succeeded` carries a result, and an empty list does not replace an error or an
expired ticket.

## Object identity

A `ResourceRef` is `source_id`, `resource_type`, and an opaque `external_id`
that the backend never changes. `identity_attribute` is declared public,
immutable, non-null, and `protected`. Rename and move do not change a
`ResourceRef`; DN, username, and path remain mutable attributes rather than
keys. Get and operation results match the exact ref: placeholder IDs, a DN in
place of an ID, and a nullable external ID are rejected. A response with a
foreign source/type or external ID is not accepted.

## Operations and guarantees

`target` is an existing `object` or a `collection`; create requires
`collection` and `effect: create`, while other operations require `object`.
The descriptor declares the guarantee, and it must match the request's
`required_guarantee`.

| Guarantee | What it confirms | Limits |
| --- | --- | --- |
| `backend_atomic` | a native conditional write by version | a version is required; without it planning is refused |
| `observed_write` | a live identity and version read before the effect | a version and `allow_observed_writes` are required; not CAS; a race with an external writer is possible |
| `observed_precondition` | pinned public expectations compared with live state | not CAS; a version is extra observation; secret channels are rejected |
| `create` | creation on a collection target with a backend ID | no preconditions, version, or external ID; without a confirmed `ResourceObject` the outcome is unknown |
| `read_only` | reading only | no writable attributes |
| `access_owner` | membership executed by the access owner | only `effect: access` and canonical `access.grant/adopt/renew/revoke` |

`effect` is `read`, `write`, `create`, `access`, or `destructive`;
`idempotency` is `safe`, `provider_key`, or `unsafe`. A destructive descriptor
is allowed only for an object target of a resource owner with `backend_atomic`
or `observed_write`, with no attributes or write channels: the backend must
support conditional deletion by immutable identity and exact version, otherwise
the operation is not declared. Create does not promise to roll back the created
resource.

An ordinary write changes only ordinary public attributes. A password uses the
separate `secret_attributes` channel, and access state (`enabled`, `locked`)
uses `security_attributes` with `mutation_class: security`; the channels are
disjoint and generic write does not replace them. A write operation that
declares writable names requires at least one supplied value, and a value equal
to the observed one still counts as supplied. An object's
`supported_operations` is the available subset of the descriptor, not the
operator's rights.

## One plan and execution owner

A manual operation and a process go through one managed operation owner in the
existing run runtime. A process submits an intent through the `resource.plan`
node, optionally waits for approval, and calls `resource.execute`. The SDK
offers no separate function that would bypass this owner and write the resource
directly.

`resource.plan` accepts a `ResourceOperationIntent`: `target`, `operation`,
`required_guarantee`, typed `values` (for example,
`{"kind":"string","value":"{{ form.display_name }}"}`), opaque `secret_refs`,
and `version`. `{"kind":"observe"}` pins the version from the first accepted
Get, while `{"kind":"exact"}` requires an exact match and is never replaced by
a fresher token; collection create uses `null`.

The API binds the intent to a real run and journal step, reserves the operation
ID and one read ticket, and the existing read drain performs the Get. A repeat
of `resource.plan` returns the same `{operation_id, plan}`; a new visit to a
loop node is a separate intent. `resource.execute` accepts only the
`operation_id` of a saved operation, calls the same owner as a manual run, and
returns the stored result rather than looking the object up again.

A graph-origin plan runs only in its own run: enqueueing over HTTP does not
bypass its approval. The first execution step binding is immutable. Raw
provider actions with `ResourceActionInput` carry the `x-urm-resource-action`
marker and are not allowed as ordinary graph action or undo steps; the worker
rejects such a call outside `resource.execute`.

## Rights: grants and capabilities

The descriptor's `permission` and `attributes` are policy input, not a grant.
The final decision considers the operator, source, type, object, operation,
and changed fields. Planning requires `sources.manage`, the declared
permission, `allow_writes = true` in the source configuration, and an explicit
scope grant; execution additionally requires `runs.start`. Rights, source
revision, and pins are rechecked when the effect lease is issued, including
calls from a process.

A target grant stores exact external IDs for an object and an empty list for a
collection; `attributes` narrows the mutable fields. There is no implicit
wildcard for an administrator: an empty object list does not allow every
object. A provider capability does not grant a right: `capabilities().actions`
lists the package's own `@action` entries, and an object's
`supported_operations` shows only the available subset of operations.

## Destination

A move receives a typed `destination: {"parent": ResourceRef, "name": ...}` in
the intent, request, and plan. `parent` is the immutable identity of the
container, not a DN, path, or name. `destination: required` declares arity:
without it a request with a destination is rejected, and with it the
destination is mandatory. Only an object target with `effect: write` of a
resource owner is allowed; the parent must be in the same source and must not
be the target itself. The provider must guard the parent by immutable
identity in the same effect; checking the parent with a read followed by
`ModifyDN` over a DN does not satisfy this, because the DN may point at another
object between the check and the operation. An observed variant keeps the
`external_writer_race` and does not turn that check into atomic parent
protection.

A move needs its own destination grant for the exact parent identity, and a
target grant for the source object does not replace it. One rule covers exactly
one combination of object type, operation, and container type, does not extend
to other operations or types, and the container must be declared in the same
provider spec with `read.get`. `destination_effect: operational_metadata` is
allowed only with `destination: required`: the backend changes the container's
service metadata, public parent attributes do not change, and the plan marks
the operation with the typed limitation `destination_parent_metadata`.

## Secrets

Only opaque `secret://...` references are allowed in an operation request, and
they are resolved through `ctx.secret`. A plaintext value never reaches the
intent, `values`, plan, diff, history, or result; the public ticket projection
replaces secret and redacted fields with `null`, and that request cannot be
executed again.

Source configuration secrets are not chosen by the operator: only fields of
the pinned `config_schema` marked `"format": "urm-secret-ref"` are accepted,
and their value is the raw secret name rather than a `secret://` URI. Strings
in fields without the marker remain literals and grant no rights. A global
secret without a payload or person owner that the caller selects requires
`secrets.manage` at admission and again at claim; a secret created by the
launch form is allowed without that right only when its
`payload_owner_request_id` matches the current run, and person-create keeps its
private binding to the original request.

## Pins and payload retention

Planning pins the source revision, provider package and content digest, the
descriptor, the action pin, and the wrapper pin. The accepted requester,
source, target, request, idempotency key, observation, safe plan, and pins are
immutable. The states `planned`, `queued`, `running`, and `unknown` do not
permit payload cleanup; an expired effect lease means unknown, not a proven
absence of a write.

A replacement retry is allowed only after a proven non-applied, retryable
failure: actor, target, operation, guarantee, values, and descriptor match, and
so do the source revision, provider digest, and action pins. A fresh observation
may refresh preconditions. A change of backend or implementation is not a
retry, and an unknown outcome forbids a replacement.

## Unknown outcome and retry

An external effect is allowed once per effect lease. The target is read before
the write for at most 10 seconds and the mutation is called for at most 60; an
expired two-minute lease becomes `unknown` and never returns to the queue. A
queued operation without a lease that makes no progress for two minutes becomes
`failed` with the code `timeout`; that is an absence of an effect, unlike an
expired running lease.

The `backend_atomic` and `observed_precondition` modes hold a durable guard on
the source, type, and immutable external ID until the result is confirmed or the
absence of an effect is proven. Unknown, lease expiry, and workflow cancellation
do not release the guard for a new write. These writes are serialized inside
URM, but not against external administrators; an observed plan discloses the
`external_writer_race` limitation before confirmation.

The worker follows one order: claim, verify the frozen identity and read the
target live, make one action call with the key `resource-operation:<id>`,
project the result, complete. An error before the call is a safe refusal with a
code; an error after the call is `effect_unknown` and a non-retryable activity
error. A local timeout before the adapter call does not turn the API's `unknown`
into `failed`: while the API keeps the outcome undefined, the journal shows the
uncertainty.

Error codes are `unsupported`, `invalid_request`, `invalid_cursor`,
`not_found`, `permission_denied`, `conflict`, `invalid_secret`, `unavailable`,
`timeout`, `invalid_provider_response`, `identity_mismatch`, and
`effect_unknown`. Only a fixed safe message leaves the system; raw backend text
and submitted values are not part of the error. `effect_unknown` never becomes
success, adoption, or an automatic retry. The graph continues only on a
confirmed `succeeded` with a safe API result, and a repeated completion returns
the stored outcome.

## Providers and example

| Provider | Identity | Boundaries |
| --- | --- | --- |
| AD | `objectGUID`, normalized by the adapter | DN is a locator; passwords are secret only; membership goes through the access owner |
| OpenLDAP | `entryUUID` | DN is a locator; no immutable ID means `unavailable`, with no DN fallback |
| Keycloak | the object `id` inside the configured realm/source | username and path are mutable; credentials are secret; roles and membership go through the access owner |

Managed creation in AD goes through ADWS with Kerberos and server identity
proof. Without ADWS it is refused before any effect, there is no fallback to
LDAP Add, and operations without a provable server-side check are not declared
atomic; explicit `*_observed` variants appear only with
`allow_observed_writes`. In OpenLDAP a move is one RFC 5805 transaction with a
container check by immutable ID and an intentional change of the parent's
service metadata. OpenLDAP membership writes are opt-in and use one RFC 5805
transaction with UUID/CSN assertions, the `memberOf` overlay and readback; the
empty asserted `Modify` also intentionally changes operational metadata.

An installable example of the same interface is the
`apps/worker/plugins/urm-inventory-netbox` package
([EXAMPLE.md](../../apps/worker/plugins/urm-inventory-netbox/EXAMPLE.md)): an
`urm.plugins` entry point, typed `config`, read methods, and an `@action`
returning `ResourceOperationResult`. The package is not part of the production
`apps/worker` dependency set.

Membership and time bounds remain with the access owner and are described in
[Access](access.md). AD creation and protocol boundaries are in [ADWS](adws.md).
The operation set and limits of the built-in integrations are in
[Providers](providers.md).
