#!/usr/bin/env node
// Seeds the read model of a retired person and their completed offboarding run
// for the e2e "Отключение" spec. The e2e job runs neither Temporal nor the
// worker (only `api`, Postgres and Keycloak), so a retired person, their
// offboarding request and the two run steps have no other way to exist; writing
// them directly is the honest way to prove the read paths. The run is
// `completed` with two steps, so the person card links it and the run page
// renders both.
//
// The person is the one `seed-people.mjs` already created (index 07, which no
// other spec touches) rather than a 26th person: `people.spec.ts` asserts the
// exact list count, and retirement is a badge on an existing row. Idempotent —
// the person and request are select-then-update, the run and its steps upsert
// on their unique keys. `pg`, `URM_API_DATABASE_URL`, run after `/readyz` and
// after `seed-people.mjs`.

import pg from 'pg';

async function runSequentially(items, fn) {
  for (const item of items) await fn(item);
}

const DATABASE_URL = process.env.URM_API_DATABASE_URL;
if (!DATABASE_URL) throw new Error('URM_API_DATABASE_URL is not set');

const RETIRED_DISPLAY_NAME = 'E2E Person 07';
const PRIMARY_SOURCE = 'e2e.people.primary';
const TEMPORAL_WORKFLOW_ID = 'e2e-offboarding-seed';
const TEMPORAL_RUN_ID = 'e2e-offboarding-seed-1';
const WORKFLOW_TYPE = 'urm.person-offboarding';
const RETIRE_REASON = 'e2e retirement';

// The two steps of a `urm.person-offboarding` run, in the order the detail view
// must render them. The access step checks closure; it never mutates a grant.
const STEPS = [
  {
    name: 'check-access',
    status: 'succeeded',
    detail: 'access closed by process',
  },
  {
    name: 'disable-mailboxes',
    status: 'succeeded',
    detail: 'disabled 1 of 1 mailbox(es)',
  },
];

const client = new pg.Client({ connectionString: DATABASE_URL });

try {
  await client.connect();

  const source = await client.query('select id from source where name = $1', [PRIMARY_SOURCE]);
  if (source.rowCount === 0) throw new Error(`source ${PRIMARY_SOURCE} is not seeded`);
  const sourceId = source.rows[0].id;

  const person = await client.query(
    'select id from person where display_name = $1 and primary_source_id = $2',
    [RETIRED_DISPLAY_NAME, sourceId],
  );
  if (person.rowCount === 0) {
    throw new Error(`person ${RETIRED_DISPLAY_NAME} is not seeded`);
  }
  const personId = person.rows[0].id;

  // `coalesce` keeps the first retirement date on a re-run: the seed must not
  // re-date a decision that already happened.
  await client.query(
    `update person
        set retired_at = coalesce(retired_at, now()),
            retire_reason = $2
      where id = $1`,
    [personId, RETIRE_REASON],
  );

  const run = await client.query(
    `insert into run
       (temporal_workflow_id, temporal_run_id, workflow_type, source_id, status, started_at, finished_at)
     values ($1, $2, $3, $4, 'succeeded', now() - interval '2 minutes', now() - interval '1 minute')
     on conflict (temporal_run_id) do update set
       status = excluded.status,
       finished_at = excluded.finished_at,
       updated_at = now()
     returning id`,
    [TEMPORAL_WORKFLOW_ID, TEMPORAL_RUN_ID, WORKFLOW_TYPE, sourceId],
  );
  const runId = run.rows[0].id;

  await runSequentially(STEPS.entries(), async ([index, step]) => {
    const stepRow = await client.query(
      `insert into run_step (run_id, node_id, phase, name)
       values ($1, $2, 'execution', $3)
       on conflict (run_id, node_id, phase) do update set
         name = excluded.name
       returning id`,
      [runId, step.name, step.name],
    );
    const stepId = stepRow.rows[0].id;
    // Read-only fixture: this fingerprint is not a claim of a journal/open call.
    // No worker executes or reopens the synthetic Temporal identity.
    await client.query(
      `insert into run_step_attempt
          (step_id, attempt, max_attempts, status, started_at, finished_at, detail, open_fingerprint)
       values ($1, 1, 1, $2,
               now() - interval '120 seconds' + make_interval(secs => $3::double precision),
               now() - interval '120 seconds' + make_interval(secs => $4::double precision),
                $5, sha256(convert_to('e2e-read-model-only', 'UTF8')))
       on conflict (step_id, attempt) do update set
         status = excluded.status,
         finished_at = excluded.finished_at,
         detail = excluded.detail`,
      [stepId, step.status, index * 10, index * 10 + 5, step.detail],
    );
  });

  const existingRequest = await client.query(
    'select id from person_offboarding_request where person_id = $1 order by created_at desc, id desc limit 1',
    [personId],
  );
  if (existingRequest.rowCount === 0) {
    await client.query(
      `insert into person_offboarding_request (person_id, reason, state, temporal_run_id)
       values ($1, $2, 'completed', $3)`,
      [personId, RETIRE_REASON, TEMPORAL_RUN_ID],
    );
  } else {
    await client.query(
      `update person_offboarding_request
          set state = 'completed', error = null, temporal_run_id = $2, updated_at = now()
        where id = $1`,
      [existingRequest.rows[0].id, TEMPORAL_RUN_ID],
    );
  }

  console.log(
    `retired ${RETIRED_DISPLAY_NAME} seeded with a completed ${WORKFLOW_TYPE} run and ${STEPS.length} step(s)`,
  );
} catch (error) {
  console.error(error);
  process.exitCode = 1;
} finally {
  await client.end();
}
