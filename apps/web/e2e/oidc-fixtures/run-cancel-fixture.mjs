import pg from 'pg';

const PROJECTS = new Set(['desktop', 'narrow']);

// The two projects own distinct rows. Reset only the caller's row so a retry
// cannot clear a parallel project's cancellation request.
export async function resetCancelRun(project) {
  if (!PROJECTS.has(project)) throw new Error(`unknown e2e project: ${project}`);
  const databaseUrl = process.env.URM_API_DATABASE_URL;
  if (!databaseUrl) throw new Error('URM_API_DATABASE_URL не задан');
  const client = new pg.Client({ connectionString: databaseUrl });
  try {
    await client.connect();
    await client.query(
      `insert into run
         (temporal_workflow_id, temporal_run_id, workflow_type, status, started_at, finished_at,
          cancel_requested_at, cancel_requested_by_principal_id)
       values ($1, $2, $3, 'running', now() - interval '1 minute', null, null, null)
       on conflict (temporal_run_id) do update set
         status = 'running',
         finished_at = null,
         cancel_requested_at = null,
         cancel_requested_by_principal_id = null,
         updated_at = now()`,
      [`e2e.cancel.${project}-workflow`, `e2e.cancel.${project}-run`, `e2e.cancel.${project}`],
    );
  } finally {
    await client.end();
  }
}
