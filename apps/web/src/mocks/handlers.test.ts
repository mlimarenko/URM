import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { setupServer } from 'msw/node';
import type { ActionDefinition, Provider } from '@/api';
import { accounts, actionCatalog, grants, groups, people, roles, runs, templates } from './db';
import { handlers } from './handlers';
import { brandingFixture } from '@/test/branding';
import { api } from '@/api';
import { NOTICE_POLICY } from '@/test/access-fixtures';

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterEach(() => {
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

describe('mock contract isolation', () => {
  it('checks exact eligibility targets without inventing grant receipts', async () => {
    const account = accounts.find(
      (item) =>
        people.some((person) => person.id === item.person_id && !person.retired_at) &&
        groups.some((group) => group.source_id === item.source_id && group.management_available),
    );
    if (!account) throw new Error('managed account fixture missing');
    const group = groups.find(
      (item) => item.source_id === account.source_id && item.management_available,
    );
    if (!group) throw new Error('managed group fixture missing');
    const post = (body: object, role = 'urm-admin') =>
      fetch('/api/access/eligibility', {
        method: 'POST',
        headers: { 'content-type': 'application/json', 'x-urm-dev-role': role },
        body: JSON.stringify(body),
      });
    const target = {
      action: 'access.grant',
      person_id: account.person_id,
      account_id: account.id,
      group_id: group.id,
    };
    expect(await (await post(target)).json()).toEqual({ eligible: true, reason: null });
    expect((await post({ ...target, source_id: group.source_id })).status).toBe(400);
    expect((await post(target, 'none')).status).toBe(403);
    expect(
      await (await post({ ...target, account_id: '00000000-0000-4000-8000-000000000001' })).json(),
    ).toEqual({ eligible: false, reason: 'target_unavailable' });
    const grant = grants.find((item) => item.person_id === account.person_id);
    if (grant) {
      expect(
        await (
          await post({ action: 'access.renew', person_id: account.person_id, grant_id: grant.id })
        ).json(),
      ).toEqual({ eligible: false, reason: 'accepted_receipt_missing' });
    }
  });
  it('preserves historical report grants with null and configured notice policies', async () => {
    const base = grants[0];
    if (!base) throw new Error('mock grants must include a report fixture');
    const missing = {
      ...base,
      id: '550e8400-e29b-41d4-a716-446655440021',
      expires_at: '2020-01-01T00:00:00Z',
      revoked_at: null,
      notice_policy: null,
    };
    const configured = {
      ...base,
      id: '550e8400-e29b-41d4-a716-446655440022',
      expires_at: '2020-01-01T00:00:00Z',
      revoked_at: null,
      notice_policy: NOTICE_POLICY,
    };
    grants.unshift(missing, configured);
    try {
      const response = await fetch('/api/reports/access-grants?state=overdue', {
        headers: { 'x-urm-dev-role': 'urm-admin' },
      });
      expect(response.status).toBe(200);
      const page = (await response.json()) as {
        items: { id: string; state: string; notice_policy: unknown }[];
      };
      expect(page.items).toEqual(
        expect.arrayContaining([
          expect.objectContaining({ id: missing.id, state: 'overdue', notice_policy: null }),
          expect.objectContaining({
            id: configured.id,
            state: 'overdue',
            notice_policy: NOTICE_POLICY,
          }),
        ]),
      );
    } finally {
      for (const item of [missing, configured]) {
        const index = grants.indexOf(item);
        if (index !== -1) grants.splice(index, 1);
      }
    }
  });
  it('refuses archival of active access without changing accounts or grants', async () => {
    const person = people.find(
      (candidate) =>
        !candidate.retired_at &&
        grants.some((grant) => grant.person_id === candidate.id && !grant.revoked_at),
    );
    if (!person) throw new Error('mock access fixture must contain an active person');
    const before = structuredClone({ person, accounts, grants });
    const response = await fetch(`/api/people/${person.id}/retire`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'x-urm-dev-role': 'urm-admin' },
      body: JSON.stringify({ reason: 'isolated archival check' }),
    });
    expect(response.status).toBe(409);
    expect(await response.text()).toBe('access must be closed by a process before person archival');
    expect({ person, accounts, grants }).toEqual(before);
  });
  it.each([
    { 'x-urm-dev-role': 'none' },
    { 'x-urm-dev-role': 'unmapped' },
    { 'x-urm-dev-role': 'urm-admin', 'x-urm-dev-scenario': 'denied' },
  ])('returns a nullable role and no permissions for %j', async (headers) => {
    const response = await fetch('/api/auth/me', { headers });
    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({ role: null, permissions: [] });
    expect((await fetch('/api/settings/roles', { headers })).status).toBe(403);
    const challenge: unknown = await (await fetch('/api/auth/csrf', { headers })).json();
    const logout = await fetch('/api/auth/logout', {
      method: 'POST',
      headers: { ...headers, 'Content-Type': 'application/json' },
      body: JSON.stringify(challenge),
    });
    expect(logout.status).toBe(204);
  });

  it('names a trace in refusal responses, as the API does', async () => {
    const response = await fetch('/api/settings/roles', { headers: { 'x-urm-dev-role': 'none' } });
    expect(response.status).toBe(403);
    expect(response.headers.get('traceparent')).toMatch(/^00-[0-9a-f]{32}-[0-9a-f]{16}-01$/);
  });

  it('defines only actual roles and preserves the mapped role contract', async () => {
    expect(roles.map((role) => role.name)).toEqual(['urm-admin', 'urm-operator', 'urm-readonly']);
    const response = await fetch('/api/auth/me', { headers: { 'x-urm-dev-role': 'urm-readonly' } });
    expect(await response.json()).toMatchObject({
      role: 'urm-readonly',
      permissions: roles.find((role) => role.name === 'urm-readonly')?.permissions,
    });
  });

  it('advertises OIDC-only auth and refuses local login rather than inventing an account', async () => {
    expect(await api.getAuthMethods()).toEqual({ oidc: true, local: false });
    await expect(
      api.loginLocal({ username: 'synthetic-user', password: 'synthetic-invalid-input' }),
    ).rejects.toMatchObject({ status: 503 });
  });

  it('requires the current CSRF challenge for logout and invalidates it after success', async () => {
    const challenge = (await (await fetch('/api/auth/csrf')).json()) as { csrf_token: string };
    expect(challenge.csrf_token).toMatch(
      /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/,
    );
    const post = (body: unknown) =>
      fetch('/api/auth/logout', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body),
      });
    for (const body of [{}, null, { csrf_token: crypto.randomUUID() }]) {
      expect((await post(body)).status).toBe(403);
    }
    expect((await post(challenge)).status).toBe(204);
    expect((await post(challenge)).status).toBe(403);
    await expect(api.logout()).resolves.toBeUndefined();
  });

  it('serves public branding and the canonical default image without an administrative role', async () => {
    const response = await fetch('/api/branding', { headers: { 'x-urm-dev-role': 'viewer' } });
    expect(response.status).toBe(200);
    expect(await response.json()).toEqual(brandingFixture);
    for (const path of [brandingFixture.logo_url, brandingFixture.favicon_url]) {
      const asset = await fetch(path);
      expect(asset.headers.get('content-type')).toBe('image/svg+xml');
      expect(asset.headers.get('x-content-type-options')).toBe('nosniff');
      expect(await asset.text()).toContain('viewBox="0 0 96 96"');
    }
    const missing = await fetch('/api/branding/00000000-0000-4000-8000-000000000000/logo');
    expect(missing.status).toBe(404);
    expect(missing.headers.get('cache-control')).toBe('no-store');
  });
  it('uses the owning provider identity for the action catalog', async () => {
    const providerResponse = await fetch('/api/providers');
    const actionResponse = await fetch('/api/actions');
    expect(providerResponse.status).toBe(200);
    expect(actionResponse.status).toBe(200);
    const catalog = (await providerResponse.json()) as Provider[];
    const definitions = (await actionResponse.json()) as ActionDefinition[];
    expect(definitions.length).toBeGreaterThan(0);
    for (const definition of definitions) {
      const owner = catalog.find((item) => item.kind === definition.provider_kinds[0]);
      if (definition.package === 'urm-access') {
        expect(definition.provider_kinds).toEqual([]);
        expect(definition.undo).toBeNull();
        expect(definition.outputs_schema).not.toBeNull();
        expect(definition).toEqual(actionCatalog.find((action) => action.name === definition.name));
        continue;
      }
      if (definition.provider_kinds.length === 0) {
        // Provider-less built-ins (resource.plan/resource.execute) have their
        // own package identity and no provider row to match.
        expect(definition.package).toBe(
          actionCatalog.find((action) => action.name === definition.name)?.package,
        );
        expect(definition.content_digest).toMatch(/^sha256:[0-9a-f]{64}$/);
        continue;
      }
      expect(owner).toBeDefined();
      expect(definition.package).toBe(owner?.package);
      expect(definition.content_digest).toBe(owner?.content_digest);
      expect(definition.distribution_version).toBe(owner?.distribution_version);
      expect(definition.description).toBe(
        actionCatalog.find((action) => action.name === definition.name)?.description,
      );
      expect(definition.content_digest).toMatch(/^sha256:[0-9a-f]{64}$/);
    }
  });

  it('returns a queued template request rather than a run detail or run-id alias', async () => {
    const template = templates.find((entry) => entry.published);
    if (!template) throw new Error('Fixture needs a published process');
    const existingRunIds = new Set(runs.map((entry) => entry.id));
    const response = await fetch(`/api/templates/${encodeURIComponent(template.name)}/run`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ variables: {}, expected_revision: template.revision }),
    });
    expect(response.status).toBe(202);
    const receipt = (await response.json()) as Record<string, unknown>;
    expect(Object.keys(receipt).sort()).toEqual([
      'created_at',
      'dry_run',
      'execution_manifest',
      'id',
      'status',
      'template_name',
      'template_revision',
    ]);
    expect(receipt).toMatchObject({
      status: 'pending',
      dry_run: false,
      template_name: template.name,
      template_revision: template.revision,
      execution_manifest: { state: 'pinned' },
    });
    expect(typeof receipt.id).toBe('string');
    expect(typeof receipt.created_at).toBe('string');
    expect(receipt).not.toHaveProperty('run_id');
    expect(receipt).not.toHaveProperty('run');
    const simulatedRun = runs.find((entry) => !existingRunIds.has(entry.id));
    expect(simulatedRun?.template_name).toBe(template.name);
    expect(simulatedRun?.id).not.toBe(receipt.id);
    expect(simulatedRun?.template_run_request_id).toBe(receipt.id);
  });

  it('has no public access mutation handlers for any actor or person', () => {
    const accessHandlers = handlers.filter((handler) =>
      /^\/api\/people\/[^/]+\/grants/.test(
        handler.info.header.replace(/^(GET|POST|PUT|DELETE) /, ''),
      ),
    );
    expect(accessHandlers.length).toBeGreaterThan(0);
    expect(accessHandlers.every((handler) => handler.info.header.startsWith('GET '))).toBe(true);
    const resourceGrantMutations = handlers.filter(
      (handler) =>
        handler.info.header.includes('/api/sources/') &&
        handler.info.header.includes('/resources/grants') &&
        /^(PUT|DELETE) /.test(handler.info.header),
    );
    expect(resourceGrantMutations).toHaveLength(2);
    expect(api).not.toHaveProperty('createGrant');
    expect(api).not.toHaveProperty('renewGrant');
    expect(api).not.toHaveProperty('revokeGrant');
  });

  it('pages a step log by cursor and answers 404 for an unknown step', async () => {
    const run = runs.find((candidate) => candidate.steps.some((step) => step.attempts.length > 0));
    const step = run?.steps.find((candidate) => candidate.attempts.length > 0);
    if (!run || !step) throw new Error('fixture must contain a run with a recorded step');
    const expectedAttempt = step.attempts.at(-1)?.attempt;
    const first = await fetch(
      `/api/runs/${run.id}/steps/${encodeURIComponent(step.id)}/logs?limit=3`,
    );
    expect(first.status).toBe(200);
    const page = (await first.json()) as {
      items: { seq: number }[];
      has_more: boolean;
      attempt: number;
    };
    expect(page.attempt).toBe(expectedAttempt);
    expect(page.items.length).toBeLessThanOrEqual(3);
    const after = page.items.at(-1)?.seq;
    if (page.has_more && after !== undefined) {
      const next = await fetch(
        `/api/runs/${run.id}/steps/${encodeURIComponent(step.id)}/logs?limit=3&after=${String(after)}`,
      );
      const nextPage = (await next.json()) as { items: { seq: number }[] };
      expect(nextPage.items.every((row) => row.seq > after)).toBe(true);
    }
    const missing = await fetch(`/api/runs/${run.id}/steps/absent/logs`);
    expect(missing.status).toBe(404);
  });

  it('authorizes the empty decision read and rejects an unknown run', async () => {
    const run = runs[0];
    if (!run) throw new Error('fixture must contain a run');
    const read = await fetch(`/api/runs/${run.id}/decisions`, {
      headers: { 'x-urm-dev-role': 'urm-operator' },
    });
    expect(read.status).toBe(200);
    expect(await read.json()).toEqual({ items: [] });

    const denied = await fetch(`/api/runs/${run.id}/decisions`, {
      headers: { 'x-urm-dev-role': 'none' },
    });
    expect(denied.status).toBe(403);

    const missing = await fetch(`/api/runs/${run.id}-absent/decisions`);
    expect(missing.status).toBe(404);
  });
});
