import { afterAll, beforeAll, expect, it } from 'vitest';
import { setupServer } from 'msw/node';
import { handlers } from './handlers';
import { sources } from './db';

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});

it('offers the declared fixture only for a successful matching get and checks the submitted ref', async () => {
  const source = sources.find((item) => item.kind === 'directory.ldap' && item.reachable);
  if (!source) throw new Error('LDAP fixture missing');
  const headers = { 'Content-Type': 'application/json', 'x-urm-dev-role': 'urm-admin' };
  const ref = { source_id: source.id, resource_type: 'user', external_id: 'user-1' };
  const submitted = await fetch(`/api/sources/${encodeURIComponent(source.name)}/resources/read`, {
    method: 'POST',
    headers,
    body: JSON.stringify({ kind: 'get', ref }),
  });
  const ticket = (await submitted.json()) as { id: string };
  const read = `/api/sources/${encodeURIComponent(source.name)}/resources/reads/${ticket.id}`;
  await fetch(read, { headers });
  await fetch(read, { headers });
  const response = await fetch(
    `/api/templates?published_only=true&resource_observation_id=${ticket.id}`,
    { headers },
  );
  const catalog = (await response.json()) as { items: { name: string }[] };
  expect(catalog.items.map((item) => item.name)).toEqual(['resource-context-example']);
  const form = await fetch('/api/templates/resource-context-example/run-form', { headers });
  expect(await form.json()).toMatchObject({
    resource_context: {
      bindings: {
        source_id: 'source_id',
        resource_type: 'resource_type',
        external_id: 'external_id',
      },
    },
  });
  const body = {
    expected_revision: 1,
    variables: { ...ref },
    resource_context: { ref, observation_id: ticket.id },
  };
  const preflight = (payload: unknown) =>
    fetch('/api/templates/resource-context-example/preflight', {
      method: 'POST',
      headers,
      body: JSON.stringify(payload),
    });
  expect((await preflight(body)).status).toBe(200);
  expect(
    (await preflight({ ...body, variables: { ...ref, external_id: 'different' } })).status,
  ).toBe(409);
  expect((await fetch('/api/templates?resource_observation_id=unknown', { headers })).status).toBe(
    409,
  );
});
