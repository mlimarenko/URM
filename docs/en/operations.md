[Docs](README.md) · [Русский](../ru/operations.md)

# Operations

This page covers a running installation: probes, startup schedules, traces,
logs, metrics, browser analytics, retention, manual cleanup, diagnosis of
external writes and the backup scope. Installation, upgrade order and key
handling are in [installation](installation.md); access control, cookies and
secrets are in [security](security.md).

## Table views

The filter icon beside a column heading opens text search, a choice of values,
or a date/number range. Filters across columns are combined; selected values
within one column match any of those values. Active conditions appear above
the table. Clear removes one column's condition; Reset filters removes all
table conditions. Changing a filter returns to the first page, and the result
count reflects the filters. Date ranges use UTC calendar days and include
both boundaries.
Duration filters use seconds. For abbreviated identifiers, enter the full
value or its prefix without the display ellipsis.

The gear at the right of the header opens Columns. The view is saved in this
browser; Reset view restores the default columns. Identity columns, required
actions and columns with an active filter cannot be hidden. Page size and
page navigation are below the table.

A recent-activity preview is not a complete registry. The external resource
browser uses the search and cursors advertised by its provider, rather than
filtering one loaded page locally. Editable drafts and partial history do not
offer filters that could hide unsaved rows or present a partial result as a
complete selection.

## Probes

The API answers three unauthenticated probes. All responses, like unversioned
`/api/*`, carry `Cache-Control: no-store`.

| Path | Result |
| --- | --- |
| `GET /healthz` | `{"status":"ok"}` when the process is alive |
| `GET /readyz` | `{"status":"ok","checks":{"database":"ok"}}` with a live Postgres |
| `GET /version` | `{"name","version","revision","built_at"}` |

`/readyz` runs `select 1` against the pool with a two-second timeout. On failure
it returns `503` with `{"status":"error","checks":{"database":"error"}}`.

`revision` and `built_at` come from build arguments (`URM_GIT_REVISION`,
`URM_BUILT_AT`) and are `null` when the build did not receive them. The runtime
never guesses a revision, so a null value means the image was built without the
argument, not that it is untagged at runtime.

The worker has a separate health listener with `/healthz` and `/readyz`, both
returning `{"status":"ok"}`. It exposes no other path; `/metrics` is not a
worker route.

The API applies its embedded SQLx migrations before it starts listening, so a
successful probe means the schema step already passed. Compose waits for the API
and Temporal before starting the worker.

## Startup schedules

On startup the worker reconciles the installation schedules it owns. When the
internal token is configured, the grant lifecycle schedule is created even on an
installation with no sources; its activities simply find no work. The interval
is one hour.

Other reconciled schedules cover source synchronization, the run drain, template
schedule firing, notification delivery, people creation, offboarding, resource
operations and reads, and periodic template schedule reconciliation. Failures
during schedule reconciliation are logged; existing schedules remain in Temporal.
The worker must first connect to Temporal to start. Failure of that initial
connection stops startup; it is not a health-only degraded mode.

Stopping a worker does not pause Temporal schedules. Plan an upgrade around that
fact, as described in [installation](installation.md).

## Traces and logs

One W3C trace spans browser, API, request row, worker activity and plugin call.
The browser sends `traceparent` with every API call, the API stores it on the
template run request, and the worker continues it in the workflow and activities.
The internal `/internal/*` routes accept the same header, so a Temporal retry
stays in the same trace.

| Variable | Default | Meaning |
| --- | --- | --- |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | unset | Full OTLP/HTTP traces endpoint; takes precedence |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | unset | General OTLP/HTTP endpoint; `/v1/traces` is appended |
| `URM_OTEL_SAMPLE_RATIO` | `0.1` | Root-trace sample ratio; an invalid value means `0.1` plus a warning |
| `URM_OTEL_ENVIRONMENT` | `unknown` | `deployment.environment` resource attribute |

Both services export OTLP/HTTP with protobuf. gRPC and protocol switching are not
supported. An empty endpoint disables export but not propagation: the services
still accept and forward `traceparent`, and logs keep `trace_id`.

Browser traces are marked sampled. Server roots (synchronization schedules,
background reconciliation) use `ParentBased(TraceIdRatioBased)`.

Logs have one route: a JSON line on stdout. The collector reads the namespace and
writes fields to the log store; there is no second log exporter. Recognized
fields include `severity_text`, `service.name`, `release`, `request_id`,
`trace_id`, `error.fingerprint`, `exception.type`, `exception.message` and
`exception.stacktrace`. Secret masking covers `secret://` references, bearer
tokens, JWTs and `password=`, `secret=`, `token=` and `authorization=` values.
Span attributes carry source, process and run ids and error codes, never
passwords, secrets or form contents.

A log line whose message changed after it was submitted may be irreversibly
replaced with `[redacted]` when new secret knowledge arrives; arbitrary
rewrites are refused and acknowledged records are not re-scanned.

Worker timing events help separate connector latency from API latency.
`internal API request duration` records `duration_ms`, `client_setup_ms` and
nullable `status_code`; duration includes client setup and close. A successful
`directory snapshot read duration` records `users_read_ms`, `groups_read_ms`
and `batch_build_ms`. `temporal_run_id` identifies the Temporal execution,
not the user-chosen workflow ID. These events do not include input values or
credential-bearing URLs.

## Metrics

Metrics are pushed over OTLP/HTTP; URM exposes no scrape endpoint, so receiver
authentication belongs to the configured collector, not to the API session.

| Variable | Default | Meaning |
| --- | --- | --- |
| `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` | unset | Full OTLP/HTTP metrics endpoint; takes precedence |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | unset | General OTLP/HTTP endpoint; `/v1/metrics` is appended |
| `URM_OTEL_ENVIRONMENT` | `unknown` | `deployment.environment` resource attribute |

An empty endpoint turns instrumentation into no-ops without affecting the
service.

Series stay under three prefixes:

- `urm.api.*` for `service.name=urm-api`: request duration, 5xx/429 responses,
  active requests, database pool state, run counters, active runs, active grants,
  pending approvals and error-reporting outcomes (`enabled`, `disabled`,
  `delivered`, `failed`, `dropped`);
- `urm.worker.*` for `service.name=urm-worker`: activity duration and plugin
  call duration, with `ok`/`error` outcomes;
- `temporal_*` for the Temporal SDK runtime: schedule-to-start latency, activity
  execution latency, worker slots and failures.

Histogram buckets are 0.1 to 600 seconds. Attribute values come from closed
sets: route templates (for example `/api/people/{person_id}`), HTTP method,
activity or action name, status code, outcome and `live`/`dry`. Raw paths, ids,
e-mail addresses, DNs, template names and resource names are not attributes. A
new attribute is a new cardinality budget, not a free field.

## Browser analytics

The frontend sends at most five event names to `POST /api/telemetry/rum`:
`web_vital`, `js_error`, `api_failure`, `navigation` and
`process_run_started`. An unknown name is a `400`. Fields are closed; extra keys
are refused. `route` is a route template, not a URL with ids or a query string.

The endpoint accepts a batch of 16 KiB and 20 events and is limited to 120
requests per minute per TCP peer with a burst of 40. The batch carries no
`traceparent`: it is analytics, not a user request. IP addresses, User-Agent,
cookies, headers, DOM content, field values and secret values are not read or
stored.

Consent has two owners and they are not mixed:

- a signed-in user's account preference through
  `GET`/`PUT /api/me/preferences/telemetry-consent`;
- before sign-in, only the browser, under the `urm.telemetry.consent` key.

No module sends data unless the state is allowed; `unknown`, a load failure or a
read/save failure counts as unknown. The server preference wins at sign-in. If
the server has no choice and the browser does, the browser value is written to
the account once. A server refusal is never overwritten by a local permission.
Enabling takes effect only after a successful save; revocation is immediate and
clears the queued events. The personal toggle needs no `settings.manage`.

Build output uses hidden source maps. The API image copies `*.map` files to
`/app/sourcemaps`, outside the served static directory, so they are not public.

## API error reporting

The API can send a cleaned event when the database read for `GET /api/runs/{id}`
fails. Validation, authorization and expected run errors are not reported.
Reporting is off without `URM_ERROR_REPORTING_DSN` and a full build SHA, and only
two DSN routes are accepted:

- the owner-designated dev receiver, an in-cluster Kubernetes Service DNS name
  over `http://` (`service.namespace.svc`, three lowercase DNS labels without a
  suffix). Its event environment is always `dev`. HTTP is permitted only within
  a mandatory Istio mutual-TLS mesh between pods: deny source egress except to
  the exact receiver Service and port with `ISTIO_MUTUAL`, and require the
  receiver to accept only the exact authorized source SPIFFE identity. Keep the
  receiver off public ingress;
- the canonical public client endpoint over `https://`
  (`glitchtip.piping.space`, default port, no other host or subdomain). Its event
  environment is `URM_OTEL_ENVIRONMENT`, the same as traces and metrics.

Every HTTPS client here and in the OTLP exporters uses the rustls stack with the
ring provider and verifies the chain and hostname against the platform trust
store; the runtime image ships `ca-certificates`. A wrong or missing trust root
fails the handshake and the event is counted as `failed`, never sent in clear.

Generic DSN syntax is not an authentication gate: the mesh controls are
prerequisites, not enforced by the DSN validator. A DSN with a different host or
port, a missing or extra path segment, a query, fragment, percent-escape or
password, or a scheme other than the route's own is rejected and reporting is
disabled. The sender uses no proxy, follows no redirects or retries, and admits
at most one event per API process every six seconds. Delivery runs off the
request path with a bounded queue and timeout; outcomes are the
`urm.api.error_reporting.events` counter.

The event contains a fixed exception, one relative source frame, the service,
environment and build SHA, and the `trace_id` tag when OpenTelemetry has a
valid request trace. Use that tag to look up the existing trace in Tempo.
The browser has no DSN and RUM does not forward to the error receiver.

## Retention

Retention policy endpoints are `GET`/`PUT /api/settings/retention`,
`POST /api/settings/retention/preview` and
`GET /api/settings/retention/history`. Reading and changing them requires both
`settings.manage` and `runs.data.cleanup`.

The policy is disabled by default. `payload_days`, `log_days` and `output_days`
are explicitly required keys and may be `null`, which means "keep without a
deadline". A numeric term is 1 to 36500 days. Enabling requires at least one
class to have a finite term; classes left `null` stay without a deadline.

`PUT` and preview require `expected_revision`; a stale revision returns `409`.
A no-op `PUT` does not bump the revision. Preview deletes nothing and shows at
most the next batch, even for a disabled draft. `batch_limit`,
`interval_seconds` and `has_more` are computed by the server. History holds
recent batch results without run content or database errors.

One scheduler tick evaluates at most 100 completed run keys, reads one more key
to decide continuation, and processes at most 25 eligible runs. Protected,
already cleaned and not-yet-due records are scanned but do not appear in preview
counters. `has_more` means keys or eligible records may remain; it does not
promise that the next page contains a candidate. The cursor advances past
skipped records and per-run errors.

The next run time is reserved in the policy under a transaction, which bounds
the installation rate across instances and survives a restart. After a
successful reservation, a crash can skip one tick until the next interval; an
uncommitted batch is rolled back.

The API, not the worker, owns automatic cleanup. A retention policy is not a
backup: it removes data that is already outside the configured horizon.

## Manual run data cleanup

`DELETE /api/runs/{id}/data` requires `runs.data.cleanup`, which is not part of
the initial role grants, and the exact full run UUID as `confirm_run_id`. The
portal offers the action only with `runs.read` and `runs.data.cleanup`.

Deletion is one transaction over journals, tool results and artifacts, step and
attempt inputs/outputs/details, form values and fingerprints, request variables,
dry-run result content and run/request errors. Request-owned secret ciphertext
becomes a tombstone: the name and explicit owner remain, and resolving the
reference returns `410`. Global credentials, schedule parameters, the published
process, Temporal history and external effects are not changed.

Run, step and attempt ids, outcomes and times, the accepted request link, audit
events and real form delivery leases/ACKs remain. A parent fence
`run_payload_cleanup` rejects later writes and exact retries; repeating `DELETE`
returns `204` without a second `run.data.cleaned` event.

Before cleanup a run must have a terminal outcome, provable identity and a
settled lifecycle. Every late form must be closed and the worker must have
confirmed delivery of its current revision. An unfinished delivery lease or an
unconfirmed revision is not turned into an ACK by cleanup. Cleaning a request
with children requires every request in the family to have a finished run with
an end time; a waiting or decided-but-unconsumed decision, an open form or an
unconfirmed revision blocks it.

Runs linked to a `resource_operation` through `temporal_run_id` or an execution
step, or to a `resource_operation_intent` through a run or step, are excluded
from payload cleanup and from tool-result cleanup regardless of status. Their
request, plan, result, error and identity stay with the resource owner.

`RunSummary.payload_cleaned_at` marks a full cleanup.
`GET /api/runs/{id}/steps/{step_id}/logs` reports `log_cleaned_at` and
`output_cleaned_at` independently. If both classes are cleaned, the page is
empty with `has_more=false` and `next_after=null`. `payload_cleanup_available`
and `payload_cleanup_unavailable_reason` (`running`, `identity_unavailable`,
`lifecycle_pending`, `resource_operation_retained`) describe eligibility and
grant no permission.

`DELETE` answers `204` when deleted or already deleted, `400` for malformed
JSON or an incomplete UUID confirmation, `401`/`403` for a missing session or
permission, `404` for an unknown run and `409` when the conditions are not met.
A partial cleanup is never committed.

## Diagnosing external writes

Start with the run: step identity, attempt, logs and tool results, then the
grant receipt or resource operation. The receipt's `effect_state`
(`pending`, `complete`, `failed`, `uncertain`), `write_in_flight`,
`required_write` and `reason_code` say what the API can prove.

- `pending` with `write_in_flight` means an operation was claimed and its
  outcome was not accepted. Do not issue another write. Stop the old worker
  processes, inspect the target system and decide manually.
- `uncertain` is an unknown external outcome, not a failure. A cancelled worker
  thread may still have changed the directory.
- `access_admission_rejected` proves only that this particular fresh command was
  rolled back before acceptance. It says nothing about directory membership.
- A successful acknowledgement proves the effect the provider reported; it does
  not prove that a new synchronization snapshot exists.

Directory creation requires a correlated identity response: OpenLDAP post-read
or AD `uSNCreated` on the same connection/invocation. A search by DN is not
proof. A lost or inconsistent reply after sending leaves `effect_unknown`, and a
repeated Add is refused. See [ADWS and directory writes](adws.md) and
[access](access.md).

Resource operations keep their own request, plan, result and errors, and hold
run payload cleanup until they are settled. Unknown and unfinished operations
cannot be cleaned away.

Notification delivery is at-least-once. The worker polls due deliveries every 60
seconds and stops after five exhausted attempts, including attempts that could
not fetch the source snapshot. SMTP acceptance followed by a lost
acknowledgement can repeat the message. A delivery failure does not change an
accepted run outcome, an expiry window or a revocation.

## Backup and restore

A recoverable installation needs consistent backups of Postgres, the Temporal
persistence data and every secret-encryption key version in use
(`URM_MASTER_KEY_V1` and any later version). Keep the private environment file
with the keys; losing it makes stored secrets unrecoverable. The compose
generator is not a rotation or upgrade command.

Test the restore on a separate installation before relying on it. After a
restore, verify authentication, secret decryption, source configuration,
published pins, pending requests, grant ownership and revocation obligations,
unknown outcomes and schedule state. An old image pointed at a newer schema is
not a verified rollback, and restoring must not repeat an external effect or
lose the right to revoke access.

Trace storage and log retention belong to the observability stack, not to the
URM database backup. Their configured horizons are not a substitute for a
database backup, and a shortened retention period does not back up anything.

The exact upgrade sequence, key handling and rollback requirements are in
[installation](installation.md).
