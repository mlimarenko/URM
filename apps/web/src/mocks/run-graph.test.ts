import { afterAll, afterEach, beforeAll, expect, it } from 'vitest';
import { setupServer } from 'msw/node';
import { api, type ProcessBody } from '@/api';
import { roles, runs, templates } from './db';
import { handlers } from './handlers';

const server = setupServer(...handlers);
const name = 'run-graph-process';
const initialRoles = structuredClone(roles);
const body: ProcessBody = {
  schema_version: 1,
  launch_form: {
    kind: 'inline',
    schema: { type: 'object', properties: {}, additionalProperties: false },
  },
  start: 'saved',
  nodes: [{ id: 'saved', type: 'set', values: { saved: true } }],
  edges: [],
};
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  server.resetHandlers();
  roles.splice(0, roles.length, ...structuredClone(initialRoles));
  const index = templates.findIndex((template) => template.name === name);
  if (index >= 0) templates.splice(index, 1);
  for (let index = runs.length - 1; index >= 0; index--) {
    if (runs[index]?.template_name === name) runs.splice(index, 1);
  }
});

async function publish() {
  await api.createTemplate({ name, body });
  return api.publishTemplate(name, 1);
}

it('reads the accepted run graph unchanged after replacement of current content', async () => {
  const published = await publish();
  const request = await api.runTemplate(name, {}, published.revision);
  const run = runs.find((run) => run.template_run_request_id === request.id);
  if (!run) throw new Error('Accepted run fixture missing');
  await api.updateTemplate(
    name,
    { ...body, nodes: [{ id: 'saved', type: 'set', values: { changed: true } }] },
    published.revision,
  );
  expect(await api.getRunGraph(run.id)).toEqual({ body });
  expect(
    (await fetch(`/api/runs/${run.id}/graph`, { headers: { 'x-urm-dev-role': 'urm-readonly' } }))
      .status,
  ).toBe(403);
  expect(
    (await fetch(`/api/runs/${run.id}/graph`, { headers: { 'x-urm-dev-scenario': 'denied' } }))
      .status,
  ).toBe(403);
});

it('retains the dry-run graph and removes it with run payloads', async () => {
  const published = await publish();
  const detail = await api.dryRunTemplate(name, {}, published.revision);
  expect(await api.getRunGraph(detail.run.id)).toEqual({ body });
  await expect(api.cleanupRunData(detail.run.id)).rejects.toMatchObject({ status: 403 });
  const admin = roles.find((role) => role.name === 'urm-admin');
  if (!admin) throw new Error('Admin role fixture missing');
  admin.permissions.push('runs.data.cleanup');
  await api.cleanupRunData(detail.run.id);
  await expect(api.getRunGraph(detail.run.id)).rejects.toMatchObject({ status: 410 });
  expect(runs.find((run) => run.id === detail.run.id)?.graph_body).toBeNull();
});

it('has no graph for a source-sync run or unknown identity', async () => {
  const sourceRun = runs.find(
    (run) => run.workflow_type === 'urm.sync-source' && !run.template_run_request_id,
  );
  if (!sourceRun) throw new Error('Source-sync fixture missing');
  await expect(api.getRunGraph(sourceRun.id)).rejects.toMatchObject({ status: 404 });
  await expect(api.getRunGraph('missing-run')).rejects.toMatchObject({ status: 404 });
});
