[Docs](README.md) · [Русский](../ru/workflows.md)

# Processes and runs

A process is one current record: a graph body, a positive revision, a published
flag and a frozen execution manifest. The API validates the body at create,
update and publish; the worker re-parses the snapshot before executing. Editing
the current record never rewrites an accepted request, a scheduled fire or a
completed run.

The API is the enforcement point. Graph actions are executed by the worker; the
API has no provider or workflow runtime.

## Graph body

`schema_version` must be `1`. A body that still carries a v1 `steps` plan is
refused with `v1_steps_plan`, and there is no compatibility parser.

```json
{
  "schema_version": 1,
  "start": "revoke_groups",
  "nodes": [
    {
      "id": "revoke_groups",
      "type": "action",
      "action": "access.revoke",
      "inputs": {
        "person_id": "{{ form.person_id }}",
        "scope": "grant",
        "grant_id": "{{ form.grant_id }}"
      }
    }
  ],
  "edges": [{ "from": "revoke_groups", "to": null }]
}
```

Required top-level keys are `schema_version`, `start`, `nodes` and `edges`. Any
other key is refused (`unknown_top_level_key`). `nodes` is a non-empty array,
`edges` is an array, and `start` names a node. Optional keys are `launch_form`,
`launch_checks`, `notifications`, `outputs`, `outputs_schema` and
`resource_context`; the last one declares the typed context contract for
resource operations, described in [resources](resources.md).

A rejected body returns every violation it finds, not only the first:

```json
{
  "violations": [
    { "node_id": "a", "code": "unknown_action", "path": "/nodes/0/action", "message": "node 'a' names unknown action 'x'" }
  ],
  "message": "node 'a' names unknown action 'x'"
}
```

`code` and `path` are the stable cross-language contract; `message` is for
people. Editing routes return `409` for a stale `expected_revision` and `422`
for a rejected body.

## Nodes and edges

Every node has `id` and `type`. `ui` and `name` are optional on any node. An
unknown type or an unknown key on a node is refused.

| `type` | Additional keys | Required |
| --- | --- | --- |
| `action` | `action`, `inputs`, `on_fail`, `retry` | `action` |
| `condition` | - | - |
| `wait` | `until` | `until` |
| `set` | `values` | - |
| `subflow` | `template`, `inputs` | `template` |
| `approval` | `assignees`, `timeout` | `assignees` |
| `form` | `form`, `timeout`, `prefill`, `checks` | `form` |
| `parallel` | — | — |
| `join` | `wait_for` (`"all"`, default `"all"`) | — |

- `parallel` fans out all outgoing branches concurrently as child Temporal tasks and `join` waits for incoming branches to synchronize before continuing.
- When an `action` step with `on_fail: rollback` fails, its `prior_outputs` are passed to its compensating action so partial changes can revert reliably.

- `ui` is a visual position `{"x": 120, "y": 40}` with exactly the finite
  numeric keys `x` and `y`. It never affects execution or the order of `nodes`.
- `name` is a display label of at most 160 characters. It is not an expression
  and never renames `id` or changes `steps.<id>` references.
- `inputs`, `values` and `prefill` are JSON objects. Strings inside them are
  templates.
- `retry` is an object with `attempts` (positive integer, default `1`) and
  `backoff` (duration string or `null`).
- `on_fail` is `rollback`, `pause`, `continue` or `fail`; an absent policy means
  `fail`.
- An `approval` timeout is a duration string or `null`; a `form` timeout must be
  a positive literal duration.
- A `condition` node has no expression of its own; it routes only through its
  outgoing edges.

Edges have `from`, `to` and an optional `when`. `to` is a node id or `null`,
which ends the run after the source node is processed. A node with no outgoing
edges also ends the run.

`when` is a bare expression without `{{ }}` delimiters and must evaluate to a
boolean. Non-booleans, undefined values and expression errors fail the step and
run rather than taking the default branch. Guards are evaluated in declaration
order and the first `true` wins. Every node with outgoing edges has exactly one
unconditional default edge, taken only when all guards are false. Every
reachable node needs a structural path to a leaf or a `null` target; a cycle
without an exit is refused.

## Expressions

Expressions are computed only in the worker, by a Jinja2
`SandboxedEnvironment` with `StrictUndefined` and autoescaping off. The API
performs a bounded syntactic pre-check (balanced delimiters, a non-blank bare
expression where one is required, and no `__` token) and never evaluates the
expression.

Namespaces available to a run:

- `form.<name>` - run variables from the accepted request;
- `steps.<id>.output.<field>` - safe outputs of action, form and subflow
  producers that are guaranteed on every structural path from `start` to the
  read;
- `vars.*` - values initialized from the frozen installation variables, which a
  preceding `set` node may extend;
- `run.id` and `run.now`.

Product filters are `translit`, `lower`, `slug`, `unique_suffix` and `date`.
JSON fields win over dictionary methods: `form.items`, `vars.keys` and
`steps.ask.output.items` read declared values. An absent field is undefined;
dunder access is blocked.

Templates inside `action.inputs`, `subflow.inputs`, `set.values`,
`wait.until`, `approval.assignees` and `form.prefill` are substituted
recursively through objects and arrays.

Two binding rules follow from the graph contract:

- A node's inputs are read before the node runs, so the producer must dominate
  that node. An edge guard runs after its source succeeds and may read the
  source's own outputs. `on_fail: continue` and `on_fail: pause` cannot promise
  an output.
- Secret references may appear only as a direct value in a
  schema-classified secret input. They cannot be interpolated, used in guards,
  `set`, subflows or mixed text.

The reserved input `source` is a configured source UUID or a template
resolving to one, never an inline configuration object. The worker substitutes
the source configuration at its boundary.

## Publication pins

Publication freezes the execution manifest: the action code identity and
schemas, the `undo` handler, launch and late forms with their origin revisions,
and published subflow snapshots. A draft has no manifest. The publication
fingerprint identifies this manifest, not the whole worker or expression engine.

Changing the body of a published process clears `published` and the pins.
`POST /api/templates/{name}/publish/preview` returns the candidate fingerprint;
republishing with changed pins requires `refresh_pins` and the matching
`expected_manifest_fingerprint`. A changed publication increments the template
revision. Accepted runs keep their original snapshot.

Changing installed plugin bytes changes their executable identity. Previously
accepted requests still require code matching their original pins; refreshing
the current template does not update those requests or make them executable on
different code. Settle affected outstanding work before replacing its worker.

`GET /api/runs/{id}/graph` returns the graph from the immutable request, not
from the current process.

## Launch, revision and schedules

Every public launch path - `POST /api/runs`, dry run, preflight and schedule
creation - requires `expected_revision`, a positive process revision. Revision
comparison, form validation, secret ownership and snapshot storage happen in
one transaction. A stale request gets `409` before secrets or a request row are
written. A draft cannot start.

`GET /api/templates/{name}/run-form` returns
`{state:"ready",revision,schema}` with the pinned launch schema. The form is
described in [forms](forms.md).

Schedules store `template_id` and `template_revision`; a new revision or a draft
blocks new fires. Repeating an accepted `fire_key` returns the same request.
`every_seconds` is an integer between 60 and 31,536,000. Creating or changing a
schedule requires `schedules.manage`; starting a run requires `runs.start`. A
body that contains access actions also requires `access.manage` at launch,
including for published subflow descendants.

The worker drains queued requests through the `urm-template-run-drain` schedule
every second. That is an admission cadence, not a latency guarantee, and busier
drains overlap. Reconciliation preserves an operator's pause and notes.

## Execution

The worker builds an execution snapshot (graph, pinned action manifests, late
forms, subflows, expression engine) and starts one `urm.run-template` workflow.
The workflow walks the graph from `start`.

A step is identified by `(run_id, node_id, phase)`, where `phase` is
`execution` or `compensation`. Attempts are numbered per node and belong to one
step; the latest attempt provides the summary, and selecting an earlier attempt
shows its own status, inputs, outputs, logs and tool results. An attempt limit
is explicit and nullable for human-form attempts; it is not an infinite-retry
sentinel.

The action side-effect token is `urm-step:sha256:` followed by the SHA-256 of
canonical JSON `{temporal_run_id,node_id,phase}`. The attempt number is not part
of the token, so a retry of one node produces one side effect, and compensation
has its own token.

## Failure policy

After an action exhausts its retries:

- `fail` stops without compensation;
- `rollback` invokes the pinned `undo` of completed actions in reverse order,
  then finishes `failed`;
- `continue` records the failure and follows the outgoing edge;
- `pause` opens a durable decision wait for `resume` or `skip`.

An `approval` node opens a decision wait for `approve` or `reject`. Approval
continues the graph; rejection fails the run without claiming that earlier
external effects were rolled back. Its optional timeout starts when the API
first opens the wait.

## Decisions

`GET /api/runs/{id}/decisions` requires `runs.read` and returns the waits with
`wait_id`, `node_id`, `occurrence`, `kind`, `status`, `revision`, `action`,
`opened_at`, `deadline_at` and `allowed_actions`. `allowed_actions` is computed
for the caller and does not itself authorize anything.

`POST /api/runs/{id}/decisions/{wait_id}` requires `runs.decide` and the
recorded assignment. A paused action needs `runs.decide`; an approval also
needs the assigned role or principal identity. The body is:

```json
{
  "decision_id": "a3bf143b-702d-4b7b-84ea-905d71524d1b",
  "expected_revision": 1,
  "action": "approve"
}
```

The decision identity, actor and action are stored with an audit event. An exact
retry returns the stored decision; a conflicting action, stale revision or
reused identity is refused. Run cancellation, completion and an expired
deadline fence new decisions.

`assignees` is a comma-separated list of explicit `role:<role-name>` or
`principal:<subject>` identifiers. Display names and implicit roles are not
authorization.

## Forms inside a run

A `form` node waits for one typed answer from the run's initiator and continues
once the answer is accepted. The definition is inline or a catalog form,
frozen at publication under the node id with its origin revision.

The wait exposes a nullable `form_wait_id` in run detail and SSE events. The
initiator reads the pinned schema through `GET /api/runs/{id}/forms/{wait_id}`
and submits `{revision, submission_id, values}`. An administrator never
substitutes for the initiator. An explicit timeout bounds the wait; without one
it is unbounded. Timeout expiry or loss of the initiator's current `runs.start`
permission fails the step and run irreversibly, and restoring the permission
does not resume them.

`prefill` supplies rendered starting values for non-secret declared fields.
Each `checks` entry names a pinned read-only form-check action, with optional
`when` and `inputs`; checks run after the answer is accepted, may read only the
non-secret `answer.*` fields, and return bounded receipts with input pointers
and reason codes `occupied`, `invalid` or `unavailable`. A failed check keeps
the wait open.

Answers are stored without a TTL until manual cleanup. Details are in
[forms](forms.md).

## Subflows

A `subflow` node starts a native Temporal child from a published template.
Publication freezes the child revision, body, manifest, input schema and output
schema recursively; editing a draft child does not change an accepted parent.
Nested pins come from the frozen tree, not the current catalog.

The parent passes rendered `inputs`, validated against the child's frozen input
schema. The child exports values through root `outputs` and `outputs_schema`;
the parent reads the exported object as `steps.<node-id>.output`. Secret child
inputs and outputs are rejected. Publication rejects cycles and trees deeper
than 32 templates.

Parent cancellation signals the active child and waits for cleanup and
compensation. A completed child's effects are not reversed by a later parent
cancellation.

## Wait

`wait.until` accepts an ISO moment, a duration (`P7D`, `PT72H`, `2h`) or a
number of seconds. An unparsable value fails the node instead of being skipped.
A naive ISO moment is read as UTC.

## Cancellation

`POST /api/runs/{id}/cancel` requires `runs.cancel` and records
`cancel_requested_at` plus an audit event without calling Temporal. The worker
picks up the request, sends the `cancel` signal to a template workflow and calls
`WorkflowHandle.cancel()` for other workflow types. The template runs available
compensations and reports its own outcome.

`canceled` means execution stopped; it is not proof that external state was
restored. Unconfirmed effects stay visible separately.

## Dry run

A dry run is queued with the same revision check but starts no Temporal
workflow. The API opens the run row up front and the worker executes the same
interpreter in-process. It never calls an action handler, never resolves
secrets, and uses each action manifest's `example_output`; every visited node is
reported as a step.

A `form` node stops the preview at the first form with a named `planned` step;
no wait is opened and nobody is notified. Dry run proves the graph shape and
declared examples, not provider behavior or external availability.

## Step logs, tool results and artifacts

`GET /api/runs/{id}/steps/{step_id}/logs` requires `runs.read`. `attempt`
selects the attempt, `after` selects rows above a sequence number, and `limit`
is 1 to 500. A page returns `items`, `attempt`, `has_more` and `next_after`.

The worker sends logs in batches of up to 25 records and flushes sparse output
within a second. Each attempt keeps at most 200 records of at most 2048
characters; truncation is marked in the text, and the last record is reserved
for an overflow notice. Log failures do not change an action's outcome.

Tool results are reported by the worker through an internal route:

- 1 to 4 results per batch, invocations numbered 1 to 64 per attempt;
- `stdout` and `stderr` are already redacted text, at most 65,536 bytes each;
- 0 to 4 artifacts per result, at most 1 MiB per decoded file and 16 MiB per
  attempt; the internal request body is limited to 32 MiB;
- `outcome` is `completed`, `timed_out`, `canceled` or `launch_failed`;
- `capture_errors` is a closed list of five names, and raw exceptions are never
  stored.

Artifacts are exact saved bytes; the API computes the size and SHA-256. An
unavailable file carries one of the reason codes `not_found`, `not_regular`,
`too_large`, `read_failed`, `sensitive_content`, `attempt_limit` or
`not_captured`.

Reading and downloading require `runs.read`; `attempt` is mandatory. A
downloaded stream writes the `run.tools.download` audit event. Download names
are built from run, attempt, invocation and stream ids, never from a step or
tool name.

`DELETE /api/runs/{id}/steps/{step_id}/tools?attempt=N` requires
`runs.tools.cleanup`, a matching `confirm_run_id`, and a terminal run. It
removes one attempt's results and artifacts and answers `204`; a later intake
retry for a cleaned attempt gets `410`.

`DELETE /api/runs/{id}/data` requires the separate `runs.data.cleanup`
permission, a full run UUID and a terminal, settled run. It removes journals,
tool results, step and attempt payloads, form answers, request variables and
dry-run results, and replaces request-owned secret ciphertext with a tombstone.
The operation is not a substitute for a backup, and runs linked to resource
operations are excluded. Retention defaults and batch limits are in
[operations](operations.md).

## Terminal notifications

`notifications` is an optional array of up to 20 literal rules in the body. An
absent array means no process messages. A rule selects `run.succeeded`,
`run.failed` or `run.canceled` and carries a subject of at most 160 characters
and a plain-text body of at most 4000 characters. `{{ }}` templates are
refused.

Recipients default to the run initiator, taken from the immutable request; an
explicit list names up to 100 existing portal identities. Channels default to
`portal` and may also include `smtp`, which requires an explicit `notify.smtp`
source and 1 to 100 valid mailbox addresses. A portal-only rule never sends
external mail, and an explicit `notify.send_message` action remains a separate
graph step.

The portal stores one row per `(run_id, rule_id, principal_id)` with the
published text. SMTP delivery is at-least-once, not exactly-once: the worker
polls due deliveries every 60 seconds and stops after five exhausted attempts.
Delivery failure does not change an accepted run outcome, an expiry window or a
revocation.

## Custom action

1. In **Processes** choose **New process**, enter a name and create the draft.
   In the block palette choose **Custom action** and download the example with
   **Download Python example**
   ([`apps/web/public/examples/onboarding/__init__.py`](../../apps/web/public/examples/onboarding/__init__.py)).
   This is trusted Python without external calls or secrets: action
   `onboarding.prepare` takes required `login`, optional `department` defaulting
   to `IT` and returns `handle` (`it/ada` for `login: ada`).
2. Save the file as `onboarding/__init__.py` in the worker plugin directory
   (default `/opt/urm/plugins`, variable `URM_WORKER_PLUGIN_DIR`). The loader
   reads each subdirectory containing `__init__.py` as `mounted.<name>`; an
   import error or an action-name collision prevents the worker from starting.
   The code runs with the worker's privileges, so review it before mounting.
   In Compose add a read-only volume to the `worker` service (paths are relative
   to `deploy/compose/docker-compose.yml`):

   ```yaml
   volumes:
     - ../../apps/web/public/examples/onboarding:/opt/urm/plugins/onboarding:ro
   ```

   Use an absolute path or a path relative to the Compose file for your own
   directory. After changing volumes, recreate the worker with
   `docker compose --env-file deploy/compose/.env -f deploy/compose/docker-compose.yml up -d worker`;
   if the volume is already mounted and only files changed, restarting the
   worker is enough. Without a restart the changed package is not executed: the
   loader does not reload code and rejects an identity mismatch.
3. After the restart reload the page, search the palette for
   `onboarding.prepare` (group `mounted.onboarding`) and add the action block
   after **Initial values** or connect it to the start. In the inspector switch
   `login` to **Reference / expression** and enter `{{ form.login }}`; leave
   `department` at its default `IT` or set a literal or reference. In **Launch
   form** add the required text field `login` (and `department` if needed).
   Later blocks read the output as `{{ steps.<id>.output.handle }}`.
4. Save and publish the draft. In the **Run** dialog fill the form and choose
   **Check**: the dry run does not call the handler or resolve secrets and uses
   `example_output` (`{"handle":"it/ada"}`), so it checks the graph and form,
   not the handler result. **Run** calls the handler after confirmation; for
   `login: " Ada "` and `department: Finance` the result is `finance/ada`.
5. After changing `onboarding/__init__.py`, restart the worker and refresh the
   published process pins: in **Pinned dependencies** choose **Check
   dependencies**, then **Update pins** and confirm the update. Publication pins
   the new digest for future runs; already accepted run and schedule snapshots
   do not change. Editing the graph body clears publication and needs a normal
   publish.
6. To call your own external system, replace the example with a
   [connector](connectors.md): a package with a `Provider` and configuration
   schema using `SecretRef`, installed as a wheel or mounted as source. Create
   the secret in **Secrets** (`secrets.manage`), store its **name** in the source
   configuration, and read the value in `ctx.secret` without returning or
   logging it. Declare a launch-form source field with `x-urm-source-kind` and
   bind the reserved action input `source` to `{{ form.<field> }}`. Limit
   `sources.manage`, `templates.publish`, `runs.start` and `secrets.manage` by
   role, worker network egress and the external service account; see
   [security](security.md) and [forms](forms.md).
