#!/usr/bin/env node
// Seeds the catalogue a template run needs, against the isolated e2e Postgres:
// a provider and a source that names it, an action manifest the template's
// steps call, the secret the source config references, and a published
// template whose body is a valid v1 body. The e2e job runs neither Temporal
// nor the worker, so a real run can never complete there; the dry run only
// opens a `run` row and queues a request (202), which is what
// `template-run.spec.ts` reads.
// Idempotent (`on conflict` on every unique key), `pg`,
// `URM_API_DATABASE_URL`, run after `/readyz` and after `seed-sources.mjs`.
//
// The action's `inputs_schema` is a deliberately small fixture schema, not a
// real plugin's: the e2e job installs no provider plugin, so the dry run must
// validate against a schema this seed owns. It carries no `writeOnly`/
// `format: "password"` property, so it is allowed on the dry-run path.

import pg from 'pg';
import { FIXTURE_CONTENT_DIGEST } from './plugin-identity.mjs';

const DATABASE_URL = process.env.URM_API_DATABASE_URL;
if (!DATABASE_URL) throw new Error('URM_API_DATABASE_URL is not set');

const PACKAGE = 'e2e-fixtures';
const PROVIDER_KIND = 'e2e.template_run.provider';
const SOURCE_NAME = 'e2e-template-run-source';
const SECRET_NAME = 'e2e-template-run-secret';
const ACTION_NAME = 'e2e.template_run.lookup';
const TEMPLATE_NAME = 'e2e-template-run';

const PROVIDER_SCHEMA = {
  type: 'object',
  required: ['endpoint', 'credential'],
  properties: {
    endpoint: { type: 'string', title: 'E2E template-run endpoint' },
    credential: {
      type: 'string',
      title: 'E2E template-run credential',
      format: 'urm-secret-ref',
    },
  },
};

const ACTION_SCHEMA = {
  type: 'object',
  required: ['source'],
  properties: {
    source: { type: 'object' },
    login: { type: 'string', title: 'E2E login' },
  },
};

const SOURCE_CONFIG = { endpoint: 'https://directory.invalid', credential: SECRET_NAME };
const OUTPUT_SCHEMA = { type: 'object' };
const LAUNCH_FORM = {
  type: 'object',
  title: 'E2E launch',
  properties: {},
  required: [],
  additionalProperties: false,
};
const EXECUTION_MANIFEST = {
  state: 'pinned',
  launch_form: LAUNCH_FORM,
  late_forms: {},
  actions: [
    {
      name: ACTION_NAME,
      package: PACKAGE,
      content_digest: FIXTURE_CONTENT_DIGEST,
      inputs_schema: ACTION_SCHEMA,
      outputs_schema: OUTPUT_SCHEMA,
      form_check: false,
      undo: null,
    },
  ],
};

// A valid v1 graph: no variables, so the run buttons can submit `{}`, and two
// action nodes with static inputs so the dry run records two planned rows.
const TEMPLATE_BODY = {
  schema_version: 1,
  launch_form: { kind: 'inline', schema: LAUNCH_FORM },
  start: 'lookup',
  nodes: [
    {
      id: 'lookup',
      type: 'action',
      action: ACTION_NAME,
      inputs: { source: SOURCE_NAME, login: 'jdoe' },
    },
    {
      id: 'verify',
      type: 'action',
      action: ACTION_NAME,
      inputs: { source: SOURCE_NAME },
    },
  ],
  edges: [
    { from: 'lookup', to: 'verify' },
    { from: 'verify', to: null },
  ],
};

const client = new pg.Client({ connectionString: DATABASE_URL });

try {
  await client.connect();

  await client.query(
    `insert into plugin_manifest (package, kind, name, config_schema, content_digest)
     values ($1, 'provider', $2, $3::jsonb, $4)
     on conflict (package, kind, name)
     do update set config_schema = excluded.config_schema,
                   content_digest = excluded.content_digest, updated_at = now()`,
    [PACKAGE, PROVIDER_KIND, JSON.stringify(PROVIDER_SCHEMA), FIXTURE_CONTENT_DIGEST],
  );

  await client.query(
    `insert into plugin_manifest (package, kind, name, inputs_schema, outputs_schema, content_digest)
     values ($1, 'action', $2, $3::jsonb, $4::jsonb, $5)
     on conflict (package, kind, name)
     do update set inputs_schema = excluded.inputs_schema, outputs_schema = excluded.outputs_schema,
                   content_digest = excluded.content_digest, updated_at = now()`,
    [
      PACKAGE,
      ACTION_NAME,
      JSON.stringify(ACTION_SCHEMA),
      JSON.stringify(OUTPUT_SCHEMA),
      FIXTURE_CONTENT_DIGEST,
    ],
  );
  console.log(`action manifest seeded: ${ACTION_NAME}`);

  // The source config references this secret by name; the dry run only checks
  // the reference exists, it never decrypts the value. The bytes are a
  // placeholder, never a real credential.
  await client.query(
    `insert into secret (name, ciphertext, nonce)
     values ($1, decode('00', 'hex'), decode('00', 'hex'))
     on conflict (name) do update set updated_at = now()`,
    [SECRET_NAME],
  );

  await client.query(
    `insert into source (name, kind, config)
     values ($1, $2, $3::jsonb)
     on conflict (name) do update set kind = excluded.kind, config = excluded.config`,
    [SOURCE_NAME, PROVIDER_KIND, JSON.stringify(SOURCE_CONFIG)],
  );
  console.log(`template-run source seeded: ${SOURCE_NAME}`);

  await client.query(
    `insert into template (name, body, published, execution_manifest)
     values ($1, $2::jsonb, true, $3::jsonb)
     on conflict (name)
     do update set body = excluded.body, published = true,
                    execution_manifest = excluded.execution_manifest,
                    revision = template.revision + 1, updated_at = now()
     where template.body is distinct from excluded.body
        or template.execution_manifest is distinct from excluded.execution_manifest
        or not template.published`,
    [TEMPLATE_NAME, JSON.stringify(TEMPLATE_BODY), JSON.stringify(EXECUTION_MANIFEST)],
  );
  console.log(`published template seeded: ${TEMPLATE_NAME}`);
} catch (error) {
  console.error(error);
  process.exitCode = 1;
} finally {
  await client.end();
}
