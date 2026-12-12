#!/usr/bin/env node
// Registers an e2e-only provider manifest in the isolated e2e Postgres.

import pg from 'pg';

async function runSequentially(items, fn) {
  for (const item of items) await fn(item);
}
import { FIXTURE_CONTENT_DIGEST } from './plugin-identity.mjs';
import { BINDING_ACTIONS } from '../binding-fixtures.ts';

const DATABASE_URL = process.env.URM_API_DATABASE_URL;
if (!DATABASE_URL) throw new Error('URM_API_DATABASE_URL is required');

const PROVIDER_PACKAGE = 'e2e-fixtures';
const PROVIDER_KIND = 'e2e.sources.generic';
const CREATE_ACTION = 'directory.create_user';
const FIXTURE_SECRET = 'e2e-sources-credential';
// Источник для спеки «синхронизировать сейчас»: заведён детерминированно, а
// заявка сброшена, чтобы повторный прогон начинался с чистого состояния.
const SYNC_SOURCE_NAME = 'e2e-sync-source';
// Источник, разрешающий запись в каталог: на нём спека создания человека
// получает настоящий 202, а не только отказ. Каталог не трогается — воркера в
// e2e-стенде нет, поэтому заявка остаётся «ожидает».
const WRITABLE_SOURCE_NAME = 'e2e-people-writable';
const PROVIDER_SCHEMA = {
  type: 'object',
  title: 'Тестовое подключение',
  required: ['endpoint', 'mode', 'labels', 'retry_count', 'credential'],
  properties: {
    endpoint: { type: 'string', title: 'E2E endpoint' },
    mode: { type: 'string', title: 'E2E mode', enum: ['read', 'write'] },
    labels: { type: 'array', title: 'E2E labels', items: { type: 'string' } },
    retry_count: { type: 'number', title: 'E2E retry count', minimum: 0 },
    optional_note: {
      anyOf: [{ type: 'string', title: 'E2E optional note' }, { type: 'null' }],
    },
    credential: {
      type: 'string',
      title: 'E2E credential',
      format: 'urm-secret-ref',
    },
    allow_writes: { type: 'boolean', title: 'Allow directory writes' },
  },
};
const SOURCE_CONFIG = {
  endpoint: 'https://directory.invalid',
  mode: 'read',
  labels: [],
  retry_count: 0,
  credential: FIXTURE_SECRET,
  allow_writes: false,
};
const WRITABLE_SOURCE_CONFIG = { ...SOURCE_CONFIG, mode: 'write', allow_writes: true };

const client = new pg.Client({ connectionString: DATABASE_URL });

try {
  await client.connect();
  await client.query(
    `insert into plugin_manifest (package, kind, name, config_schema, content_digest)
     values ($1, 'provider', $2, $3::jsonb, $4)
     on conflict (package, kind, name)
     do update set config_schema = excluded.config_schema,
                   content_digest = excluded.content_digest, updated_at = now()`,
    [PROVIDER_PACKAGE, PROVIDER_KIND, JSON.stringify(PROVIDER_SCHEMA), FIXTURE_CONTENT_DIGEST],
  );
  console.log(`source provider seeded: ${PROVIDER_KIND}`);
  // Only a manifest, not an installed plugin: the isolated e2e stand has no
  // worker, and the fixture endpoint is deliberately non-routable.
  await client.query(
    `insert into plugin_manifest (package, kind, name, inputs_schema, outputs_schema, content_digest)
     values ($1, 'action', $2, '{"type":"object"}'::jsonb, '{"type":"object"}'::jsonb, $3)
     on conflict (package, kind, name)
     do update set inputs_schema = excluded.inputs_schema, outputs_schema = excluded.outputs_schema,
                   content_digest = excluded.content_digest, updated_at = now()`,
    [PROVIDER_PACKAGE, CREATE_ACTION, FIXTURE_CONTENT_DIGEST],
  );
  await client.query(
    `insert into secret (name, ciphertext, nonce)
     values ($1, decode('00', 'hex'), decode('00', 'hex'))
     on conflict (name) do update set updated_at = now()`,
    [FIXTURE_SECRET],
  );
  await runSequentially(BINDING_ACTIONS, async (action) => {
    await client.query(
      `insert into plugin_manifest (package, kind, name, inputs_schema, outputs_schema, content_digest)
       values ($1, 'action', $2, $3::jsonb, $4::jsonb, $5)
       on conflict (package, kind, name)
       do update set inputs_schema = excluded.inputs_schema, outputs_schema = excluded.outputs_schema,
                     content_digest = excluded.content_digest, updated_at = now()`,
      [
        PROVIDER_PACKAGE,
        action.name,
        JSON.stringify(action.inputs),
        JSON.stringify(action.outputs),
        FIXTURE_CONTENT_DIGEST,
      ],
    );
  });
  await client.query(
    `insert into source (name, kind, config)
     values ($1, $2, $3::jsonb)
     on conflict (name)
     do update set kind = excluded.kind, config = excluded.config, sync_requested_at = null`,
    [SYNC_SOURCE_NAME, PROVIDER_KIND, JSON.stringify(SOURCE_CONFIG)],
  );
  console.log(`sync source seeded: ${SYNC_SOURCE_NAME}`);
  await client.query(
    `insert into source (name, kind, config)
     values ($1, $2, $3::jsonb)
     on conflict (name)
     do update set kind = excluded.kind, config = excluded.config`,
    [WRITABLE_SOURCE_NAME, PROVIDER_KIND, JSON.stringify(WRITABLE_SOURCE_CONFIG)],
  );
  console.log(`writable source seeded: ${WRITABLE_SOURCE_NAME}`);
} catch (error) {
  console.error(error);
  process.exitCode = 1;
} finally {
  await client.end();
}
