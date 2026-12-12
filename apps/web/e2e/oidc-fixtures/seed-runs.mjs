#!/usr/bin/env node
// Seeds one workflow-run row — and the two steps of that run — for the e2e
// "Запуски" section, against the source `seed-people.mjs` already created. The
// e2e job runs neither Temporal nor the worker, so a reported run and its
// steps have no other way to exist; seeding the read model directly is the
// honest way to prove the read path and its join to `source`. Idempotent
// (`on conflict` on `temporal_run_id`, then on `(run_id, node_id, phase)`),
// `pg`, `URM_API_DATABASE_URL`, run after `/readyz` and after `seed-people.mjs`.
//
// URM-121: `run_step` owns only identity and the display label; status,
// timestamps, detail, inputs and outputs belong to `run_step_attempt`. The
// steps are recorded execution nodes, so the canvas maps them by `node_id`.

import pg from 'pg';

async function runSequentially(items, fn) {
  for (const item of items) await fn(item);
}

const DATABASE_URL = process.env.URM_API_DATABASE_URL;
if (!DATABASE_URL) throw new Error('URM_API_DATABASE_URL is not set');

const SOURCE_NAME = 'e2e.people.primary';
const TEMPORAL_WORKFLOW_ID = 'e2e-runs-seed';
const TEMPORAL_RUN_ID = 'e2e-runs-seed-1';
const WORKFLOW_TYPE = 'urm.sync-source';

// The two steps of a `SyncSource` run the detail view must render in order:
// the source load and the snapshot push. `node_id` is the opaque graph node;
// the attempt carries the status and the sanitized outputs exactly as the
// worker reports them (`sync.py` closes `urm.push-snapshot` with
// `outputs={accounts, groups, memberships}` and no `detail`).
const STEPS = [
  {
    node_id: 'urm.load-source',
    name: 'urm.load-source',
    status: 'succeeded',
    detail: 'directory.ldap',
    outputs: null,
  },
  {
    node_id: 'urm.push-snapshot',
    name: 'urm.push-snapshot',
    status: 'succeeded',
    detail: null,
    outputs: { accounts: 2, groups: 1, memberships: 1 },
  },
];

const client = new pg.Client({ connectionString: DATABASE_URL });

try {
  await client.connect();

  const source = await client.query('select id from source where name = $1', [SOURCE_NAME]);
  if (source.rowCount === 0) throw new Error(`source ${SOURCE_NAME} is not seeded`);
  const sourceId = source.rows[0].id;

  const run = await client.query(
    `insert into run
       (temporal_workflow_id, temporal_run_id, workflow_type, source_id, status, started_at, finished_at)
     values ($1, $2, $3, $4, 'succeeded', now() - interval '1 minute', now())
     on conflict (temporal_run_id) do update set
       status = excluded.status,
       finished_at = excluded.finished_at,
       updated_at = now()
     returning id`,
    [TEMPORAL_WORKFLOW_ID, TEMPORAL_RUN_ID, WORKFLOW_TYPE, sourceId],
  );
  const runId = run.rows[0].id;

  await runSequentially(STEPS.entries(), async ([index, step]) => {
    const startedAt = index * 10;
    const finishedAt = index * 10 + 5;
    const stepRow = await client.query(
      `insert into run_step (run_id, node_id, phase, name)
       values ($1, $2, 'execution', $3)
       on conflict (run_id, node_id, phase) do update set
         name = excluded.name
       returning id`,
      [runId, step.node_id, step.name],
    );
    const stepId = stepRow.rows[0].id;
    // Read-only fixture: this fingerprint is not a claim of a journal/open call.
    // No worker executes or reopens the synthetic Temporal identity.
    await client.query(
      `insert into run_step_attempt
          (step_id, attempt, max_attempts, status, started_at, finished_at, detail, outputs, open_fingerprint)
       values ($1, 1, 1, $2,
               now() - interval '60 seconds' + make_interval(secs => $3::double precision),
               now() - interval '60 seconds' + make_interval(secs => $4::double precision),
                $5, $6::jsonb, sha256(convert_to('e2e-read-model-only', 'UTF8')))
       on conflict (step_id, attempt) do update set
         status = excluded.status,
         finished_at = excluded.finished_at,
         detail = excluded.detail,
         outputs = excluded.outputs`,
      [
        stepId,
        step.status,
        startedAt,
        finishedAt,
        step.detail,
        step.outputs === null ? null : JSON.stringify(step.outputs),
      ],
    );
    if (step.node_id === 'urm.push-snapshot') {
      await client.query(
        `insert into run_tool_result
          (step_id,attempt,invocation,tool,started_at,finished_at,outcome,exit_code,stdout,stderr)
         values ($1,1,1,'fixture.report',now(),now(),'completed',0,'safe output','')
         on conflict (step_id,attempt,invocation) do nothing`,
        [stepId],
      );
      await client.query(
        `insert into run_tool_artifact (step_id,attempt,invocation,ordinal,name,content,unavailable_reason)
         values ($1,1,1,1,$2,$3,null), ($1,1,1,2,'private.zip',null,'sensitive_content')
         on conflict (step_id,attempt,invocation,ordinal) do nothing`,
        [stepId, 'Отчёт_'.repeat(20) + 'архив.zip', Buffer.from([0, 255, 128, 13, 10])],
      );
    }
  });

  console.log(`run seeded with ${STEPS.length} step(s): ${WORKFLOW_TYPE} for ${SOURCE_NAME}`);
} catch (error) {
  console.error(error);
  process.exitCode = 1;
} finally {
  await client.end();
}
