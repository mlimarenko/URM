#!/usr/bin/env node
// Called after /readyz, against the e2e-only Postgres. The login test must
// exercise the actual OIDC callback, not a mocked RoleResolution result.
import pg from 'pg';
import { AMBIGUOUS_ROLE_MAPPINGS } from './ambiguous-roles.mjs';

async function runSequentially(items, fn) {
  for (const item of items) await fn(item);
}

const databaseUrl = process.env.URM_API_DATABASE_URL;
if (!databaseUrl) throw new Error('URM_API_DATABASE_URL is required');

const client = new pg.Client({ connectionString: databaseUrl });

try {
  await client.connect();
  await client.query('begin');
  await client.query(
    `insert into group_role_mapping (group_name, role_id)
     select 'inbox-readers', id from role where name = 'urm-readonly'
     on conflict (group_name) do update set role_id = excluded.role_id`,
  );
  await runSequentially(AMBIGUOUS_ROLE_MAPPINGS, async ({ group, role, permission }) => {
    const seededPermission = await client.query('select id from permission where name = $1', [
      permission,
    ]);
    if (seededPermission.rowCount !== 1) {
      throw new Error(`missing migration permission: ${permission}`);
    }
    await client.query('insert into role (name) values ($1) on conflict (name) do nothing', [role]);
    await client.query(
      `insert into role_permission (role_id, permission_id)
       select r.id, p.id from role r join permission p on p.name = $2 where r.name = $1
       on conflict (role_id, permission_id) do nothing`,
      [role, permission],
    );
    const mapping = await client.query(
      `insert into group_role_mapping (group_name, role_id)
       select $1, id from role where name = $2
       on conflict (group_name) do update set role_id = excluded.role_id`,
      [group, role],
    );
    if (mapping.rowCount !== 1) throw new Error(`missing role mapping for ${group}`);
  });
  await client.query('commit');
  console.log('ambiguous OIDC role mappings seeded in the isolated e2e database');
} catch (error) {
  console.error(error);
  process.exitCode = 1;
} finally {
  await client.end();
}
