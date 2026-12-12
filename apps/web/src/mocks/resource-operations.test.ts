import { afterAll, beforeAll, expect, it } from 'vitest';
import { setupServer } from 'msw/node';
import type {
  ResourceObject,
  ResourceOperationRequest,
  ResourceOperationTicket,
} from '@/api/resource-types';
import type { ResourceBatchTicket } from '@/api/resource-batches';
import { buildResourceOperationRequest } from '@/components/urm/resource-operation-model';
import { handlers } from './handlers';
import { sources } from './db';
import { mockResourceDescriptor } from './source-resources';

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
const headers = { 'Content-Type': 'application/json', 'x-urm-dev-role': 'urm-admin' };
const source = sources.find((item) => item.kind === 'directory.ldap' && item.reachable);
if (!source) throw new Error('LDAP fixture missing');
const sourceId = source.id;
function required<T>(value: T | undefined): T {
  if (value === undefined) throw new Error('fixture item missing');
  return value;
}
const base = `/api/sources/${encodeURIComponent(source.name)}/resources`;
const send = (path: string, body: unknown) =>
  fetch(`${base}${path}`, { method: 'POST', headers, body: JSON.stringify(body) });
const get = (path: string) => fetch(`${base}${path}`, { headers });

async function observed(externalId: string) {
  const ref = { source_id: sourceId, resource_type: 'user', external_id: externalId };
  const response = await send('/read', { kind: 'get', ref });
  const read = (await response.json()) as { id: string };
  await get(`/reads/${read.id}`);
  await get(`/reads/${read.id}`);
  return { ref, observation: read.id };
}

async function update(externalId: string, field: 'name' | 'description' = 'name') {
  const { ref, observation } = await observed(externalId);
  const before =
    field === 'name'
      ? `user ${externalId.slice(5).padStart(2, '0')}`
      : externalId === 'user-2'
        ? null
        : `Resource ${externalId.slice(5)}`;
  const request: ResourceOperationRequest = {
    target: { kind: 'object', ref },
    operation: 'update',
    required_guarantee: 'observed_precondition',
    values: { [field]: 'updated' },
    preconditions: { version: null, expectations: { [field]: { kind: 'present', value: before } } },
    destination: null,
  };
  return { kind: 'request' as const, request, observation_id: observation };
}

it('plans from a captured Get, queues and returns a safe applied result', async () => {
  const selection = await update('user-1');
  const key = crypto.randomUUID();
  const response = await send('/operations', {
    request: selection.request,
    observation_id: selection.observation_id,
    idempotency_key: key,
  });
  expect(response.status).toBe(201);
  const ticket = (await response.json()) as ResourceOperationTicket;
  const replay = await send('/operations', {
    request: selection.request,
    observation_id: selection.observation_id,
    idempotency_key: key,
  });
  expect((await replay.json()) as ResourceOperationTicket).toMatchObject({ id: ticket.id });
  expect(ticket.plan).toMatchObject({
    guarantee: 'observed_precondition',
    limitations: ['external_writer_race'],
    changes: [{ attribute: 'name', before: 'user 01', after: 'updated' }],
  });
  expect(ticket.plan.limitations).not.toContain('destination_parent_metadata');
  const confirmed = await fetch(`${base}/operations/${ticket.id}/execute`, {
    method: 'POST',
    headers,
  });
  expect((await confirmed.json()) as ResourceOperationTicket).toMatchObject({ status: 'queued' });
  expect(
    (await (await get(`/operations/${ticket.id}`)).json()) as ResourceOperationTicket,
  ).toMatchObject({ status: 'running' });
  expect(
    (await (await get(`/operations/${ticket.id}`)).json()) as ResourceOperationTicket,
  ).toMatchObject({
    status: 'succeeded',
    result: {
      status: 'applied',
      changed_attributes: ['name'],
      resource: { attributes: { name: 'updated' } },
    },
  });
});

it('plans structured reference lists without accepting a label in place of a Ref', async () => {
  const { ref, observation } = await observed('user-1');
  const linked = { source_id: sourceId, resource_type: 'group', external_id: 'group-1' };
  const request: ResourceOperationRequest = {
    target: { kind: 'object', ref },
    operation: 'update',
    required_guarantee: 'observed_precondition',
    values: { related_resources: [linked] },
    preconditions: { version: null, expectations: { related_resources: { kind: 'absent' } } },
    destination: null,
  };
  const response = await send('/operations', {
    request,
    observation_id: observation,
    idempotency_key: crypto.randomUUID(),
  });
  expect(response.status).toBe(201);
  expect(await response.json()).toMatchObject({
    request: { values: { related_resources: [linked] } },
  });
  const invalid = await send('/operations', {
    request: { ...request, values: { related_resources: 'group-1' } },
    observation_id: observation,
    idempotency_key: crypto.randomUUID(),
  });
  expect(invalid.status).toBe(409);
});

it('projects create secret references out of request, plan and result', async () => {
  const request: ResourceOperationRequest = {
    target: { kind: 'collection', ref: { source_id: source.id, resource_type: 'user' } },
    operation: 'create',
    required_guarantee: 'create',
    values: { name: 'new', credential: 'secret://fixture-only' },
    preconditions: { version: null, expectations: {} },
    destination: null,
  };
  const response = await send('/operations', {
    request,
    idempotency_key: crypto.randomUUID(),
    observation_id: null,
  });
  const ticket = (await response.json()) as ResourceOperationTicket;
  expect(response.status).toBe(201);
  expect(JSON.stringify(ticket)).not.toContain('secret://fixture-only');
  expect(ticket.plan.changes.find((change) => change.attribute === 'credential')).toMatchObject({
    redacted: true,
    before: null,
    after: null,
  });
  await fetch(`${base}/operations/${ticket.id}/execute`, { method: 'POST', headers });
  await get(`/operations/${ticket.id}`);
  const result: unknown = await (await get(`/operations/${ticket.id}`)).json();
  expect(JSON.stringify(result)).not.toContain('secret://fixture-only');
  expect(result).toMatchObject({
    status: 'succeeded',
    result: { resource: { redacted_fields: ['credential'] } },
  });
});

it('plans an atomic credential reset without reading the redacted old value', async () => {
  const { ref, observation } = await observed('user-1');
  const read = (await (await get(`/reads/${observation}`)).json()) as { result: ResourceObject };
  expect(read.result.redacted_fields).toContain('credential');
  const type = required(
    mockResourceDescriptor(source.kind)?.types.find((item) => item.name === 'user'),
  );
  const operation = required(type.operations.find((item) => item.name === 'reset'));
  const reference = 'reset-fixture-reference';
  const request = buildResourceOperationRequest(
    type,
    operation,
    { kind: 'object', ref },
    { credential: reference },
    read.result,
  );
  const response = await send('/operations', {
    request,
    observation_id: observation,
    idempotency_key: crypto.randomUUID(),
  });
  expect(response.status).toBe(201);
  const ticket = (await response.json()) as ResourceOperationTicket;
  expect(ticket.request.values).toEqual({ credential: null });
  expect(ticket.plan.changes).toEqual([
    { attribute: 'credential', before: null, after: null, redacted: true },
  ]);
  expect(JSON.stringify(ticket)).not.toContain(reference);
});

it('keeps mixed batch selections including planning failure, failed and unknown outcomes', async () => {
  const selections = await Promise.all([
    update('user-1'),
    update('user-2'),
    update('user-3', 'description'),
    update('user-4'),
  ]);
  const created = await send('/batches', {
    idempotency_key: crypto.randomUUID(),
    concurrency: 3,
    items: selections,
  });
  let batch = (await created.json()) as ResourceBatchTicket;
  expect(batch.items).toHaveLength(4);
  expect(batch.items.map((item) => item.ordinal)).toEqual([0, 1, 2, 3]);
  expect(required(required(batch.items[2]).attempts[0]).planning_failure).toBe('conflict');
  const confirmed = await send(`/batches/${batch.id}/confirm`, {
    revision: batch.revision,
    round_id: required(batch.rounds[0]).id,
  });
  expect(confirmed.status).toBe(202);
  batch = (await (await get(`/batches/${batch.id}`)).json()) as ResourceBatchTicket;
  batch = (await (await get(`/batches/${batch.id}`)).json()) as ResourceBatchTicket;
  expect(
    batch.items.map(
      (item) =>
        required(item.attempts[0]).ticket?.status ?? required(item.attempts[0]).planning_failure,
    ),
  ).toEqual(['succeeded', 'failed', 'conflict', 'unknown']);
  const retry = await send(`/batches/${batch.id}/retry`, {
    revision: batch.revision,
    idempotency_key: crypto.randomUUID(),
    items: [{ item_id: required(batch.items[3]).id }],
  });
  expect(retry.status).toBe(409);
});

it('stopping a round leaves pending work unstarted and permits its explicit retry', async () => {
  const selections = await Promise.all([update('user-1'), update('user-5')]);
  let batch = (await (
    await send('/batches', {
      idempotency_key: crypto.randomUUID(),
      concurrency: 1,
      items: selections,
    })
  ).json()) as ResourceBatchTicket;
  batch = (await (
    await send(`/batches/${batch.id}/confirm`, {
      revision: batch.revision,
      round_id: required(batch.rounds[0]).id,
    })
  ).json()) as ResourceBatchTicket;
  batch = (await (
    await send(`/batches/${batch.id}/stop`, {
      revision: batch.revision,
      round_id: required(batch.rounds[0]).id,
    })
  ).json()) as ResourceBatchTicket;
  expect(batch.rounds[0]).toMatchObject({
    state: 'stopped',
    members: [{ admission: 'admitted' }, { admission: 'pending' }],
  });
  batch = (await (await get(`/batches/${batch.id}`)).json()) as ResourceBatchTicket;
  expect(required(required(batch.items[1]).attempts[0]).ticket?.status).toBe('planned');
  const response = await send(`/batches/${batch.id}/retry`, {
    revision: batch.revision,
    idempotency_key: crypto.randomUUID(),
    items: [{ item_id: required(batch.items[1]).id }],
  });
  expect(response.status).toBe(201);
  expect((await response.json()) as ResourceBatchTicket).toMatchObject({
    rounds: [{ state: 'stopped' }, { state: 'planned' }],
  });
});

it('an unknown fixture outcome retains its only admission slot', async () => {
  const items = await Promise.all([update('user-4'), update('user-5')]);
  let batch = (await (
    await send('/batches', { idempotency_key: crypto.randomUUID(), concurrency: 1, items })
  ).json()) as ResourceBatchTicket;
  batch = (await (
    await send(`/batches/${batch.id}/confirm`, {
      revision: batch.revision,
      round_id: required(batch.rounds[0]).id,
    })
  ).json()) as ResourceBatchTicket;
  batch = (await (await get(`/batches/${batch.id}`)).json()) as ResourceBatchTicket;
  batch = (await (await get(`/batches/${batch.id}`)).json()) as ResourceBatchTicket;
  expect(required(required(batch.items[0]).attempts[0]).ticket?.status).toBe('unknown');
  expect(required(required(batch.items[1]).attempts[0]).ticket?.status).toBe('planned');
  expect(required(batch.rounds[0]).members[1]).toMatchObject({ admission: 'pending' });
});
it('plans an atomic credential reset sent as an opaque secret reference', async () => {
  const secretName = 'fixture-vault-entry';
  const ref = { source_id: sourceId, resource_type: 'user', external_id: 'user-1' };
  const read = (await (await send('/read', { kind: 'get', ref })).json()) as { id: string };
  await get(`/reads/${read.id}`);
  const readTicket = (await (await get(`/reads/${read.id}`)).json()) as {
    result: { version: string | null };
  };
  const observed = readTicket.result;
  const request: ResourceOperationRequest = {
    target: { kind: 'object', ref },
    operation: 'reset',
    required_guarantee: 'backend_atomic',
    values: { credential: `secret://${secretName}` },
    preconditions: { version: observed.version, expectations: {} },
    destination: null,
  };
  const response = await send('/operations', {
    request,
    observation_id: read.id,
    idempotency_key: crypto.randomUUID(),
  });
  expect(response.status).toBe(201);
  const ticket = (await response.json()) as ResourceOperationTicket;
  expect(ticket.request.values).toEqual({ credential: null });
  expect(ticket.plan.changes).toEqual([
    { attribute: 'credential', before: null, after: null, redacted: true },
  ]);
  expect(JSON.stringify(ticket)).not.toContain(secretName);
});

it('derives the destination metadata warning from the operation descriptor', async () => {
  const ref = { source_id: sourceId, resource_type: 'group', external_id: 'group-1' };
  const submitted = (await (await send('/read', { kind: 'get', ref })).json()) as { id: string };
  await get(`/reads/${submitted.id}`);
  const observation = (await (await get(`/reads/${submitted.id}`)).json()) as {
    result: { version: string | null };
  };
  const response = await send('/operations', {
    request: {
      target: { kind: 'object', ref },
      operation: 'move',
      required_guarantee: 'backend_atomic',
      values: {},
      preconditions: { version: observation.result.version, expectations: {} },
      destination: {
        parent: { source_id: sourceId, resource_type: 'ou', external_id: 'ou-1' },
        name: 'renamed',
      },
    },
    observation_id: submitted.id,
    idempotency_key: crypto.randomUUID(),
  });
  expect(response.status).toBe(201);
  const ticket = (await response.json()) as ResourceOperationTicket;
  expect(ticket.plan.limitations).toEqual(['destination_parent_metadata']);
});
