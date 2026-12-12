import { afterEach, describe, expect, it, vi } from 'vitest';
import { api } from './index';
import { request, ApiError } from './http';
import type { Components } from './generated/schema';

afterEach(() => vi.unstubAllGlobals());

function reply(value: unknown, status = 200) {
  const fetch = vi
    .fn<(url: RequestInfo | URL, init?: RequestInit) => Promise<Response>>()
    .mockImplementation(() =>
      Promise.resolve(
        new Response(JSON.stringify(value), {
          status,
          headers: { 'content-type': 'application/json' },
        }),
      ),
    );
  vi.stubGlobal('fetch', fetch);
  return fetch;
}

function sentBody(fetch: ReturnType<typeof reply>): unknown {
  const body = fetch.mock.calls[0]?.[1]?.body;
  if (typeof body !== 'string') throw new Error('a JSON request body is required');
  return JSON.parse(body) as unknown;
}

describe('canonical API contracts', () => {
  it('serializes scoped run filters as one query value', async () => {
    const fetch = reply({ items: [], total: 0 });
    const filters = '{"status":{"values":["failed","running"]}}';
    await api.listRuns({ template_name: 'demo process', filters, limit: 25, offset: 50 });
    const input = fetch.mock.calls[0]?.[0];
    if (typeof input !== 'string') throw new Error('a URL string is required');
    const url = new URL(input, 'http://localhost');
    expect(url.pathname).toBe('/api/runs');
    expect(url.searchParams.get('template_name')).toBe('demo process');
    expect(url.searchParams.get('filters')).toBe(filters);
    expect(url.searchParams.get('offset')).toBe('50');
  });

  it('reads the run graph from the run-owned endpoint', async () => {
    const body = {
      schema_version: 1,
      start: 'saved',
      nodes: [{ id: 'saved', type: 'set', values: {} }],
      edges: [],
    };
    const fetch = reply({ body });
    expect(await api.getRunGraph('run/id')).toEqual({ body });
    expect(fetch).toHaveBeenCalledExactlyOnceWith(
      '/api/runs/run%2Fid/graph',
      expect.objectContaining({ method: 'GET' }),
    );
  });
  it.each([{}, { body: null }, { body: { schema_version: 1, steps: [] } }])(
    'rejects malformed run graph responses %j',
    async (response) => {
      reply(response);
      await expect(api.getRunGraph('run-1')).rejects.toThrow();
    },
  );
  it.each([403, 404, 410])('preserves run graph boundary status %s', async (status) => {
    reply({}, status);
    await expect(api.getRunGraph('run-1')).rejects.toMatchObject({ status });
  });
  it.each([
    { oidc: true, local: false },
    { oidc: false, local: true },
    { oidc: true, local: true },
    { oidc: false, local: false },
  ])('reads explicit auth method availability %j', async (methods) => {
    const fetch = reply(methods);
    expect(await api.getAuthMethods()).toEqual(methods);
    expect(fetch).toHaveBeenCalledWith(
      '/api/auth/methods',
      expect.objectContaining({ credentials: 'same-origin' }),
    );
  });

  it.each([{}, { oidc: true }, { oidc: 'true', local: false }, null])(
    'rejects malformed availability instead of inventing a fallback: %j',
    async (body) => {
      reply(body);
      await expect(api.getAuthMethods()).rejects.toThrow();
    },
  );

  it.each(['login', 'logout'] as const)(
    'fetches a CSRF challenge before the %s write',
    async (action) => {
      const challenge = { csrf_token: crypto.randomUUID() };
      const fetch = reply(challenge);
      fetch
        .mockResolvedValueOnce(
          new Response(JSON.stringify(challenge), {
            headers: { 'content-type': 'application/json' },
          }),
        )
        .mockResolvedValueOnce(new Response(null, { status: 204 }));
      const credentials = { username: 'synthetic-user', password: 'synthetic-invalid-input' };
      await (action === 'login' ? api.loginLocal(credentials) : api.logout());
      expect(fetch).toHaveBeenCalledTimes(2);
      expect(fetch.mock.calls[0]?.[0]).toBe('/api/auth/csrf');
      expect(fetch.mock.calls[0]?.[1]?.body).toBeUndefined();
      expect(fetch.mock.calls[1]?.[0]).toBe(
        action === 'login' ? '/api/auth/local/login' : '/api/auth/logout',
      );
      expect(fetch.mock.calls[1]?.[1]).toMatchObject({
        method: 'POST',
        credentials: 'same-origin',
      });
      expect(fetch.mock.calls[1]?.[1]?.body).toBe(
        JSON.stringify(action === 'login' ? { ...credentials, ...challenge } : challenge),
      );
    },
  );

  it.each(['login', 'logout'] as const)(
    'does not send %s when the challenge is malformed or unavailable',
    async (action) => {
      for (const invalid of [{}, { csrf_token: 'not-a-uuid' }, { csrf_token: null }]) {
        const fetch = reply(invalid);
        await expect(
          action === 'login'
            ? api.loginLocal({ username: 'synthetic-user', password: 'synthetic-invalid-input' })
            : api.logout(),
        ).rejects.toThrow();
        expect(fetch).toHaveBeenCalledTimes(1);
      }
      const fetch = reply({}, 503);
      await expect(
        action === 'login'
          ? api.loginLocal({ username: 'synthetic-user', password: 'synthetic-invalid-input' })
          : api.logout(),
      ).rejects.toMatchObject({ status: 503 });
      expect(fetch).toHaveBeenCalledTimes(1);
    },
  );

  it.each([401, 403, 429, 503])(
    'preserves local-login HTTP %s without exposing the response body',
    async (status) => {
      const fetch = reply({ csrf_token: crypto.randomUUID() });
      fetch
        .mockResolvedValueOnce(
          new Response(JSON.stringify({ csrf_token: crypto.randomUUID() }), {
            headers: { 'content-type': 'application/json' },
          }),
        )
        .mockResolvedValueOnce(new Response('private authentication detail', { status }));
      const result = api.loginLocal({
        username: 'synthetic-user',
        password: 'synthetic-invalid-input',
      });
      await expect(result).rejects.toBeInstanceOf(ApiError);
      await expect(result).rejects.toMatchObject({ status });
      await expect(result).rejects.not.toHaveProperty('message', 'private authentication detail');
    },
  );

  it('encodes tool result ownership and sends exact cleanup confirmation', async () => {
    const read = reply({ items: [], cleaned_at: null });
    await api.getRunToolResults('run/id', 'step/name', { attempt: 3 });
    expect(read.mock.calls[0]?.[0]).toBe('/api/runs/run%2Fid/steps/step%2Fname/tools?attempt=3');
    const remove = vi.fn().mockResolvedValue(new Response(null, { status: 204 }));
    vi.stubGlobal('fetch', remove);
    await api.cleanupRunToolResults('run/id', 'step/name', { attempt: 3 });
    expect(remove).toHaveBeenCalledWith(
      '/api/runs/run%2Fid/steps/step%2Fname/tools?attempt=3',
      expect.objectContaining({
        method: 'DELETE',
        body: JSON.stringify({ confirm_run_id: 'run/id' }),
      }),
    );
  });

  it('sends full run confirmation to the canonical broad cleanup endpoint', async () => {
    const remove = vi.fn().mockResolvedValue(new Response(null, { status: 204 }));
    vi.stubGlobal('fetch', remove);
    await api.cleanupRunData('run/id');
    expect(remove).toHaveBeenCalledExactlyOnceWith(
      '/api/runs/run%2Fid/data',
      expect.objectContaining({
        method: 'DELETE',
        credentials: 'same-origin',
        body: JSON.stringify({ confirm_run_id: 'run/id' }),
      }),
    );
  });

  it('forwards abort signals to both binary and tool-output downloads', async () => {
    const fetch = vi
      .fn()
      .mockImplementation(() => Promise.resolve(new Response('synthetic bytes')));
    vi.stubGlobal('fetch', fetch);
    const controller = new AbortController();
    await api.downloadRunToolOutput(
      'run',
      'step',
      1,
      { attempt: 1, stream: 'stdout' },
      controller.signal,
    );
    await api.downloadRunToolArtifact('run', 'step', 1, 1, { attempt: 1 }, controller.signal);
    for (const call of fetch.mock.calls) {
      expect(call[1]).toMatchObject({ signal: controller.signal });
    }
  });

  it('downloads the explicit tool invocation and stream, preserving cleanup status errors', async () => {
    const fetch = vi.fn().mockResolvedValue(
      new Response('[redacted]\n', {
        headers: { 'content-type': 'text/plain; charset=utf-8' },
      }),
    );
    vi.stubGlobal('fetch', fetch);
    const blob = await api.downloadRunToolOutput('run/id', 'step/name', 7, {
      attempt: 3,
      stream: 'stderr',
    });
    expect(await blob.text()).toBe('[redacted]\n');
    expect(fetch).toHaveBeenCalledWith(
      '/api/runs/run%2Fid/steps/step%2Fname/tools/7/output?attempt=3&stream=stderr',
      expect.objectContaining({ credentials: 'same-origin' }),
    );
    fetch.mockResolvedValue(new Response('private backend details', { status: 410 }));
    await expect(
      api.downloadRunToolOutput('run/id', 'step/name', 7, { attempt: 3, stream: 'stderr' }),
    ).rejects.toMatchObject({ status: 410 });
  });

  it('downloads the exact binary artifact without text decoding and preserves ownership', async () => {
    const bytes = new Uint8Array([0, 255, 128, 13, 10]);
    const fetch = vi
      .fn()
      .mockResolvedValue(
        new Response(bytes, { headers: { 'content-type': 'application/octet-stream' } }),
      );
    vi.stubGlobal('fetch', fetch);
    const blob = await api.downloadRunToolArtifact('run/id', 'step/id', 7, 3, { attempt: 2 });
    expect(new Uint8Array(await blob.arrayBuffer())).toEqual(bytes);
    expect(fetch).toHaveBeenCalledWith(
      '/api/runs/run%2Fid/steps/step%2Fid/tools/7/artifacts/3?attempt=2',
      expect.objectContaining({ credentials: 'same-origin' }),
    );
  });

  it('keeps catalog schema types and CAS conditions at the form write boundaries', async () => {
    const schema = {
      type: 'object',
      title: 'Form',
      properties: {
        enabled: { type: 'boolean', title: 'Enabled', default: false },
        count: { type: 'integer', title: 'Count', default: 0 },
      },
      required: [],
      additionalProperties: false,
    };
    const writes = [
      {
        send: () => api.createForm({ name: 'form', schema }),
        path: '/api/forms',
        method: 'POST',
        body: { name: 'form', schema },
      },
      {
        send: () => api.updateForm('form', { expected_revision: 7, schema }),
        path: '/api/forms/form',
        method: 'PUT',
        body: { expected_revision: 7, schema },
      },
      {
        send: () => api.publishForm('form', { expected_revision: 8 }),
        path: '/api/forms/form/publish',
        method: 'POST',
        body: { expected_revision: 8 },
      },
    ];
    for (const { send, path, method, body } of writes) {
      const fetch = reply({});
      await send();
      expect(fetch.mock.calls[0]?.[0]).toBe(path);
      expect(fetch.mock.calls[0]?.[1]?.method).toBe(method);
      expect(sentBody(fetch)).toEqual(body);
    }
  });
  it('reads the paginated catalog and current form resource', async () => {
    const fetch = reply({ items: [], total: 0 });
    expect(await api.listForms({ limit: 20, offset: 40 })).toEqual({ items: [], total: 0 });
    expect(fetch.mock.calls[0]?.[0]).toBe('/api/forms?limit=20&offset=40');
    const currentFetch = reply({ revision: 2, published: true });
    await api.getForm('team/form');
    expect(currentFetch.mock.calls[0]?.[0]).toBe('/api/forms/team%2Fform');
  });
  it('rejects overlong or directory-unsafe person fields before HTTP', () => {
    const input = {
      source_name: 'directory',
      login: 'jane.doe',
      given_name: 'Jane',
      surname: 'Doe',
      mail: 'jane@example.test',
    };
    for (const patch of [
      { source_name: 's'.repeat(256) },
      { login: 'a'.repeat(65) },
      { given_name: 'J'.repeat(101) },
      { surname: 'Doe,Admin' },
      { mail: `${'a'.repeat(250)}@example.test` },
      { given_name: 'Jane\nDoe' },
    ]) {
      expect(api.createPersonSchema.safeParse({ ...input, ...patch }).success).toBe(false);
    }
  });
  it('sends canvas positions with every graph write so they survive a save', async () => {
    const body = {
      schema_version: 1 as const,
      start: 'record',
      nodes: [{ id: 'record', type: 'set' as const, values: {}, ui: { x: 1, y: 2 } }],
      edges: [],
    };
    const writes: (() => Promise<unknown>)[] = [
      () => api.createTemplate({ name: 'new', body }),
      () => api.updateTemplate('new', body, 7),
    ];
    for (const write of writes) {
      const fetch = reply({});
      await write();
      const sent = sentBody(fetch) as {
        body: { nodes: { ui?: { x: number; y: number } }[] };
      };
      expect(sent.body.nodes[0]?.ui).toEqual({ x: 1, y: 2 });
    }
  });
  it('replaces the current process with a revision condition', async () => {
    const fetch = reply({
      name: 'transfer',
      revision: 2,
      published: false,
      updated_at: 'later',
      body: {},
    });
    await api.updateTemplate(
      'transfer',
      {
        schema_version: 1,
        start: 'finish',
        nodes: [{ id: 'finish', type: 'set', values: {} }],
        edges: [],
      },
      7,
    );
    expect(fetch.mock.calls[0]?.[0]).toBe('/api/templates/transfer');
    expect(fetch.mock.calls[0]?.[1]?.method).toBe('PUT');
    expect(sentBody(fetch)).toMatchObject({
      expected_revision: 7,
      body: { start: 'finish' },
    });
  });
  it('preserves explicit terminal branches and ordered guards in graph writes', async () => {
    const body = {
      schema_version: 1 as const,
      start: 'check',
      nodes: [
        { id: 'check', type: 'condition' as const },
        { id: 'record', type: 'set' as const, values: { result: true } },
      ],
      edges: [
        { from: 'check', to: null, when: 'form.enabled == False' },
        { from: 'check', to: 'record' },
      ],
    };
    const fetch = reply({});
    await api.updateTemplate('demo', body, 3);
    expect(sentBody(fetch)).toEqual({ body, expected_revision: 3 });
  });
  it('publishes the encoded current template with its exact revision', async () => {
    const fetch = reply({});
    await api.publishTemplate('team/process', 9);
    expect(fetch.mock.calls[0]?.[0]).toBe('/api/templates/team%2Fprocess/publish');
    expect(fetch.mock.calls[0]?.[1]?.method).toBe('POST');
    expect(sentBody(fetch)).toEqual({ expected_revision: 9 });
  });
  it('reads the grants list envelope, not a demo array', async () => {
    reply({ items: [], total: 0, limit: 50, offset: 0 });
    expect(await api.listGrants('person')).toEqual([]);
  });
  it('reads templates and schedules envelopes', async () => {
    reply({ items: [], total: 0, limit: 50, offset: 0 });
    expect(await api.listTemplates()).toEqual([]);
    reply({ items: [] } satisfies Components['schemas']['TemplateScheduleList']);
    expect(await api.listSchedules('onboarding')).toEqual([]);
  });
  it('supplies the source name required by PUT', async () => {
    const fetch = reply({});
    await api.updateSource('directory', { kind: 'directory.ldap', config: {} });
    expect(sentBody(fetch)).toEqual({
      name: 'directory',
      kind: 'directory.ldap',
      config: {},
    });
  });
  it('retains the canonical person request id', async () => {
    reply({ id: 'request-id', state: 'pending', person_id: null, error: null });
    expect(
      await api.createPerson({
        source_name: 'directory',
        login: 'new',
        given_name: 'A',
        surname: 'B',
        mail: 'a@example.test',
      }),
    ).toHaveProperty('id', 'request-id');
  });
  it('does not mistake a template request id for a run id', async () => {
    reply({
      id: 'request-id',
      status: 'pending',
      template_name: 'onboarding',
      template_revision: 1,
      dry_run: false,
      created_at: '2026-09-27T00:00:00Z',
    });
    const result = await api.runTemplate('onboarding', {}, 1);
    expect(result).toHaveProperty('status', 'pending');
    expect(result).not.toHaveProperty('run_id');
  });
  it('sends the displayed revision and typed values for every form-consuming endpoint', async () => {
    const variables = { enabled: false, count: 0, groups: ['team-a'], empty: [] };
    const run = reply({});
    await api.runTemplate('demo', variables, 7);
    expect(sentBody(run)).toEqual({ variables, expected_revision: 7 });
    const dry = reply({});
    await api.dryRunTemplate('demo', variables, 7);
    expect(sentBody(dry)).toEqual({ variables, expected_revision: 7 });
    const preflight = reply({});
    await api.preflightTemplate('demo', variables, 7);
    expect(sentBody(preflight)).toEqual({ variables, expected_revision: 7 });
    const schedule = reply({});
    await api.createSchedule('demo', { every_seconds: 3600, variables, expected_revision: 7 });
    expect(sentBody(schedule)).toEqual({ every_seconds: 3600, variables, expected_revision: 7 });
  });
  it('preserves text 422 errors instead of failing JSON parsing', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue(new Response('invalid input', { status: 422 })),
    );
    await expect(request('/people')).rejects.toEqual(
      new ApiError(422, 'Проверьте обязательные поля и отмеченные ошибки.'),
    );
  });
  it('does not expose raw server-side failure bodies to the UI', async () => {
    vi.stubGlobal(
      'fetch',
      vi
        .fn()
        .mockResolvedValue(
          new Response('relation "person" does not exist at character 15', { status: 500 }),
        ),
    );
    await expect(api.listPeople({ limit: 20 })).rejects.toMatchObject({
      status: 500,
      message: 'Серверная ошибка. Повторите запрос или обратитесь к администратору.',
    });
  });
  it('rejects an empty 200 body rather than presenting undefined as a successful list', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response('', { status: 200 })));
    await expect(api.listPeople({ limit: 20 })).rejects.toMatchObject({
      status: 200,
      message: 'Empty API response',
    });
  });
  it('encodes source names as one URL segment', async () => {
    const fetch = reply({});
    await api.deleteSource('branch/a?b');
    expect(fetch.mock.calls[0]?.[0]).toBe('/api/sources/branch%2Fa%3Fb');
  });
  it('encodes run and step names as path segments and forwards the log cursor', async () => {
    const fetch = reply({
      items: [],
      has_more: false,
      next_after: null,
      attempt: 2,
      cleaned_at: null,
    });
    await api.getRunStepLogs('run/1', 'step a/b', { after: 5, attempt: 2, limit: 100 });
    expect(fetch.mock.calls[0]?.[0]).toBe(
      '/api/runs/run%2F1/steps/step%20a%2Fb/logs?after=5&attempt=2&limit=100',
    );
  });
});
