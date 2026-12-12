import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { setupServer } from 'msw/node';
import { api } from '@/api';
import type { ProcessBody } from '@/api/types';
import { forms, runs, schedules, templates } from './db';
import { handlers } from './handlers';

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  server.resetHandlers();
  for (const name of ['cas-process', 'catalog-process']) {
    const index = templates.findIndex((item) => item.name === name);
    if (index >= 0) templates.splice(index, 1);
  }
  const form = forms.findIndex((item) => item.name === 'cas-form');
  if (form >= 0) forms.splice(form, 1);
});

const schema = { type: 'object', properties: {}, required: [], additionalProperties: false };
const body: ProcessBody = {
  schema_version: 1,
  launch_form: { kind: 'inline', schema },
  start: 'finish',
  nodes: [{ id: 'finish', type: 'set', values: {} }],
  edges: [{ from: 'finish', to: null }],
};

async function post(path: string, payload: unknown) {
  return fetch(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(payload),
  });
}

describe('current authoring mock contracts', () => {
  it('replaces current templates, fences stale writes and publishes idempotently', async () => {
    expect(await api.createTemplate({ name: 'cas-process', body })).toMatchObject({
      revision: 1,
      published: false,
    });
    expect(await api.getTemplate('cas-process')).toMatchObject({ execution_manifest: null });
    expect(await api.updateTemplate('cas-process', structuredClone(body), 1)).toMatchObject({
      revision: 1,
    });
    expect(await api.publishTemplate('cas-process', 1)).toMatchObject({
      revision: 2,
      published: true,
      execution_manifest: { state: 'pinned', late_forms: {}, launch_form: schema },
    });
    expect(await api.publishTemplate('cas-process', 2)).toMatchObject({ revision: 2 });
    expect(await api.updateTemplate('cas-process', structuredClone(body), 2)).toMatchObject({
      revision: 2,
      published: true,
    });
    const changed = {
      ...body,
      nodes: [{ id: 'finish', type: 'set' as const, values: { changed: true } }],
    };
    await expect(api.updateTemplate('cas-process', changed, 1)).rejects.toMatchObject({
      status: 409,
    });
    expect(await api.updateTemplate('cas-process', changed, 2)).toMatchObject({
      revision: 3,
      published: false,
      execution_manifest: null,
    });
    await expect(api.getRunForm('cas-process')).rejects.toMatchObject({ status: 409 });
    expect(await api.listTemplates({ published_only: true })).not.toContainEqual(
      expect.objectContaining({ name: 'cas-process' }),
    );
  });

  it('keeps forms in one row and resolves immutable catalog pins at publication', async () => {
    expect(await api.createForm({ name: 'cas-form', schema })).toMatchObject({
      revision: 1,
      published: false,
    });
    expect(await api.publishForm('cas-form', { expected_revision: 1 })).toMatchObject({
      revision: 2,
      published: true,
    });
    expect(await api.publishForm('cas-form', { expected_revision: 2 })).toMatchObject({
      revision: 2,
    });
    expect(
      await api.updateForm('cas-form', { schema: structuredClone(schema), expected_revision: 2 }),
    ).toMatchObject({ revision: 2, published: true });
    const catalogBody: ProcessBody = {
      ...body,
      launch_form: { kind: 'catalog', name: 'cas-form' },
    };
    await api.createTemplate({ name: 'catalog-process', body: catalogBody });
    const published = await api.publishTemplate('catalog-process', 1);
    expect(published).toMatchObject({
      revision: 2,
      execution_manifest: {
        launch_form: schema,
        launch_form_origin: { kind: 'catalog', name: 'cas-form', revision: 2 },
      },
    });
    const changed = { ...schema, title: 'Changed' };
    expect(
      await api.updateForm('cas-form', { schema: changed, expected_revision: 2 }),
    ).toMatchObject({ revision: 3, published: false });
    await expect(
      api.updateForm('cas-form', { schema, expected_revision: 2 }),
    ).rejects.toMatchObject({ status: 409 });
    expect(await api.getRunForm('catalog-process')).toEqual({
      state: 'ready',
      revision: 2,
      schema,
      resource_context: null,
    });
    expect(await api.publishTemplate('catalog-process', 2)).toEqual(published);
    await api.publishForm('cas-form', { expected_revision: 3 });
    expect(await api.publishTemplate('catalog-process', 2)).toEqual(published);
    await api.updateTemplate(
      'catalog-process',
      { ...catalogBody, nodes: [{ id: 'finish', type: 'set', values: { changed: true } }] },
      2,
    );
    expect(await api.publishTemplate('catalog-process', 3)).toMatchObject({
      revision: 4,
      execution_manifest: { launch_form: changed, launch_form_origin: { revision: 4 } },
    });
  });

  it.each(['run', 'dry-run', 'preflight', 'schedules'])(
    'rejects absent, invalid and stale revisions before %s acceptance',
    async (endpoint) => {
      await api.createTemplate({ name: 'cas-process', body });
      await api.publishTemplate('cas-process', 1);
      const before = { runs: runs.length, schedules: schedules.length };
      for (const [expected_revision, status] of [
        [undefined, 400],
        [0, 400],
        ['2', 400],
        [1, 409],
      ] as const) {
        const response = await post(`/api/templates/cas-process/${endpoint}`, {
          expected_revision,
          variables: {},
          every_seconds: 60,
        });
        expect(response.status).toBe(status);
      }
      expect({ runs: runs.length, schedules: schedules.length }).toEqual(before);
      const response = await post(`/api/templates/cas-process/${endpoint}`, {
        expected_revision: 2,
        variables: {},
        every_seconds: 60,
      });
      expect(response.status).toBe(endpoint === 'run' ? 202 : endpoint === 'schedules' ? 201 : 200);
      if (endpoint === 'schedules') {
        const receipt = (await response.json()) as Record<string, unknown>;
        expect(receipt.template_revision).toBe(2);
        expect(typeof receipt.template_id).toBe('string');
      }
    },
  );

  it('requires CAS on both publication boundaries and rejects malformed bodies', async () => {
    await api.createTemplate({ name: 'cas-process', body });
    await api.createForm({ name: 'cas-form', schema });
    for (const path of ['/api/templates/cas-process/publish', '/api/forms/cas-form/publish']) {
      expect((await post(path, {})).status).toBe(400);
      expect((await post(path, null)).status).toBe(400);
    }
    expect((await post('/api/forms', { name: 'bad', schema: [] })).status).toBe(422);
    expect((await post('/api/templates', { name: 'bad', body: null })).status).toBe(422);
  });

  it('does not register authoring history or draft aliases', () => {
    expect(
      handlers.filter((handler) => /\/versions(?:\/|$)|\/draft(?:\/|$)/.test(handler.info.header)),
    ).toEqual([]);
  });
});
