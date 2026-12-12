#!/usr/bin/env node
// Seeds four historical access grants for one account/group pair. The unified
// registry shows one current row with two conflicting active assignments;
// history retains the current row and both revoked assignments. The e2e job
// runs neither Temporal nor the worker, so these rows prove the read path only.
//
// Person 15 is the point of this seed: `access-grants.spec.ts` creates and
// revokes grants for `E2E Person 01` at runtime under fullyParallel, and the
// report expects a fixed set of rows. No spec mutates Person 15.
// Run once after `seed-people.mjs` in a fresh harness database; grants are retained.

import { readFileSync } from 'node:fs';
import pg from 'pg';

async function runSequentially(items, fn) {
  for (const item of items) await fn(item);
}

const GRANT_SQL = readFileSync(new URL('./access-grant-report.sql', import.meta.url), 'utf8');

const DATABASE_URL = process.env.URM_API_DATABASE_URL;
if (!DATABASE_URL) throw new Error('URM_API_DATABASE_URL is not set');

// Same source, person, account and group `seed-people.mjs` created.
const SOURCE_NAME = 'e2e.people.primary';
const PERSON_NAME = 'E2E Person 15';
const ACCOUNT_EXTERNAL_ID = 'e2e-person-15';
const GROUP_EXTERNAL_ID = 'e2e-people-admins';

// `expires` and `revoked` are intervals relative to `now()`; the four rows make
// overlapping active assignments plus automatic and manual revocation history.
// Напоминания здесь не настроены: stages пуст, поэтому строки остаются
// валидными по контракту и не добавляют текст в компактные строки реестра.
const GRANTS = [
  {
    label: 'approaching',
    expires: '2 days',
    revoked: null,
    revokeReason: null,
    applyState: 'recorded',
  },
  {
    label: 'overdue',
    expires: '-1 day',
    revoked: null,
    revokeReason: null,
    applyState: 'recorded',
  },
  {
    label: 'expired_revoked',
    expires: '-2 days',
    revoked: '-1 day',
    revokeReason: 'expired',
    applyState: 'recorded',
  },
  {
    label: 'manual',
    expires: '10 days',
    revoked: '-1 hour',
    revokeReason: 'manual',
    applyState: 'recorded',
  },
];

const client = new pg.Client({ connectionString: DATABASE_URL });

try {
  await client.connect();

  const source = await client.query('select id from source where name = $1', [SOURCE_NAME]);
  if (source.rowCount === 0) throw new Error(`source ${SOURCE_NAME} is not seeded`);
  const sourceId = source.rows[0].id;

  const person = await client.query(
    'select id from person where display_name = $1 and primary_source_id = $2',
    [PERSON_NAME, sourceId],
  );
  if (person.rowCount === 0) throw new Error(`person ${PERSON_NAME} is not seeded`);
  const personId = person.rows[0].id;

  const account = await client.query(
    'select id from account where source_id = $1 and external_id = $2',
    [sourceId, ACCOUNT_EXTERNAL_ID],
  );
  if (account.rowCount === 0) throw new Error(`account ${ACCOUNT_EXTERNAL_ID} is not seeded`);
  const accountId = account.rows[0].id;

  const group = await client.query(
    'select id from directory_group where source_id = $1 and external_id = $2',
    [sourceId, GROUP_EXTERNAL_ID],
  );
  if (group.rowCount === 0) throw new Error(`group ${GROUP_EXTERNAL_ID} is not seeded`);
  const groupId = group.rows[0].id;

  await client.query('begin');
  const existing = await client.query('select id from access_grant where person_id = $1 limit 1', [
    personId,
  ]);
  if (existing.rowCount !== 0) {
    throw new Error('access grant fixtures require a fresh harness database');
  }

  await runSequentially(GRANTS, async (grant) => {
    await client.query(GRANT_SQL, [
      personId,
      accountId,
      groupId,
      grant.expires,
      grant.revoked,
      grant.revokeReason,
      grant.applyState,
    ]);
  });
  await client.query('commit');

  console.log(
    `access grants report seeded with ${GRANTS.length} grant(s) for ${PERSON_NAME}: ${GRANTS.map((grant) => grant.label).join(', ')}`,
  );
} catch (error) {
  console.error(error);
  process.exitCode = 1;
} finally {
  await client.end();
}
