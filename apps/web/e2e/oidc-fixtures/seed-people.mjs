#!/usr/bin/env node
// Сидирует каталог людей для e2e (список/пагинация/фильтр/карточка):
// два source ('e2e.people.primary' с capabilities, 'e2e.people.secondary' с
// capabilities=null — честность о возможностях), 26 person
// (портал показывает 25 строк за раз — 26 даёт вторую страницу с реальными
// данными, а не пустую), одна group с двумя участниками, и один "мульти"
// человек с учётками в обоих источниках сразу: `source_id` в GET /api/people
// фильтрует по account.source_id (LEFT JOIN), а не по
// person.primary_source_id — без этой учётки фильтр по source остался бы
// непроверенным в ровно том месте, где он расходится с наивным ожиданием.
// `pg`, URM_API_DATABASE_URL, select-then-insert/on-conflict — идемпотентен,
// запускается ПОСЛЕ /readyz.

import pg from 'pg';
import { FIXTURE_CONTENT_DIGEST } from './plugin-identity.mjs';

async function runSequentially(items, fn) {
  for (const item of items) await fn(item);
}

const DATABASE_URL = process.env.URM_API_DATABASE_URL;
if (!DATABASE_URL) throw new Error('URM_API_DATABASE_URL не задан');

const PEOPLE_COUNT = 26;
const MULTI_SOURCE_INDEX = 25; // "E2E Person 25" — учётки в обоих source
const PRIMARY_SOURCE = 'e2e.people.primary';
const SECONDARY_SOURCE = 'e2e.people.secondary';
const GROUP_EXTERNAL_ID = 'e2e-people-admins';

function personName(index) {
  return `E2E Person ${String(index).padStart(2, '0')}`;
}

async function ensureSource(client, name, kind, capabilities, config = {}) {
  const result = await client.query(
    `insert into source (name, kind, capabilities, config, memberships_observed_at)
     values ($1, $2, $3::jsonb, $4::jsonb, now())
     on conflict (name) do update set kind = excluded.kind, config = excluded.config,
         memberships_observed_at = excluded.memberships_observed_at
     returning id`,
    [
      name,
      kind,
      capabilities === null ? null : JSON.stringify(capabilities),
      JSON.stringify(config),
    ],
  );
  return result.rows[0].id;
}

async function ensurePerson(client, displayName, primarySourceId) {
  const existing = await client.query(
    'select id from person where display_name = $1 and primary_source_id = $2',
    [displayName, primarySourceId],
  );
  if (existing.rowCount > 0) return existing.rows[0].id;
  const inserted = await client.query(
    'insert into person (display_name, primary_source_id) values ($1, $2) returning id',
    [displayName, primarySourceId],
  );
  return inserted.rows[0].id;
}

async function ensureAccount(client, sourceId, externalId, personId, attributes) {
  const result = await client.query(
    `insert into account (source_id, external_id, person_id, attributes)
     values ($1, $2, $3, $4::jsonb)
     on conflict (source_id, external_id)
     do update set person_id = excluded.person_id, attributes = excluded.attributes
     returning id`,
    [sourceId, externalId, personId, JSON.stringify(attributes)],
  );
  return result.rows[0].id;
}

async function ensureGroup(client, sourceId, externalId) {
  const result = await client.query(
    `insert into directory_group (source_id, external_id, attributes)
     values ($1, $2, '{"membership_support":"member_dn"}')
     on conflict (source_id, external_id) do update set attributes = excluded.attributes
     returning id`,
    [sourceId, externalId],
  );
  return result.rows[0].id;
}

async function ensureMembership(client, accountId, groupId) {
  await client.query(
    `insert into group_membership (account_id, group_id) values ($1, $2)
     on conflict (account_id, group_id) do nothing`,
    [accountId, groupId],
  );
}

// Идемпотентная связь «человек → руководитель»: тот же upsert по первичному
// ключу, что и у остальных сущностей сида. Проекты Playwright делят один
// каталог, поэтому повторный запуск сида не должен падать.
const client = new pg.Client({ connectionString: DATABASE_URL });

try {
  await client.connect();
  // A manifest-only writable source: there is no directory worker in this stand.
  const packageName = 'e2e-people-access';
  const kind = 'e2e.people.directory';
  await client.query(
    `insert into plugin_manifest (package, kind, name, config_schema, content_digest)
      values ($1, 'provider', $2, '{"type":"object","properties":{"allow_writes":{"type":"boolean"}}}'::jsonb, $3)
      on conflict (package, kind, name) do nothing`,
    [packageName, kind, FIXTURE_CONTENT_DIGEST],
  );
  await runSequentially(
    ['directory.add_to_groups', 'directory.remove_from_groups'],
    async (name) => {
      await client.query(
        `insert into plugin_manifest (package, kind, name, inputs_schema, outputs_schema, content_digest)
        values ($1, 'action', $2, '{"type":"object"}'::jsonb, '{"type":"object"}'::jsonb, $3)
        on conflict (package, kind, name) do nothing`,
        [packageName, name, FIXTURE_CONTENT_DIGEST],
      );
    },
  );
  const primarySourceId = await ensureSource(
    client,
    PRIMARY_SOURCE,
    kind,
    {
      reset_password: true,
      disable: true,
    },
    { allow_writes: true },
  );
  const secondarySourceId = await ensureSource(client, SECONDARY_SOURCE, 'ad', null);
  const groupId = await ensureGroup(client, primarySourceId, GROUP_EXTERNAL_ID);
  await runSequentially(['desktop', 'narrow'], async (viewport) => {
    await runSequentially(['term', 'indefinite'], async (term) => {
      await ensureGroup(client, primarySourceId, `e2e-access-${viewport}-${term}`);
    });
  });

  await runSequentially(
    Array.from({ length: PEOPLE_COUNT }, (_, index) => index + 1),
    async (index) => {
      const displayName = personName(index);
      const personId = await ensurePerson(client, displayName, primarySourceId);
      const externalId = `e2e-person-${String(index).padStart(2, '0')}`;
      const attributes = { email: `${externalId}@example.test` };
      const accountId = await ensureAccount(
        client,
        primarySourceId,
        externalId,
        personId,
        attributes,
      );

      if (index <= 2) {
        await ensureMembership(client, accountId, groupId);
      }

      if (index === MULTI_SOURCE_INDEX) {
        await ensureAccount(client, secondarySourceId, externalId, personId, {
          email: `${externalId}@secondary.example.test`,
        });
      }
    },
  );

  console.log(`каталог людей засеян: ${PEOPLE_COUNT} person, 2 source, 5 group`);
} catch (error) {
  console.error(error);
  process.exitCode = 1;
} finally {
  await client.end();
}
