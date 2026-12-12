import { http, HttpResponse } from 'msw';
import type { ResourceGrantSelector, ResourceOperationGrant } from '@/api/resource-types';
import { sourceByName } from './db';
import { mockPrincipals } from './principal-directory';

type Guard = (request: Request, required: string | string[] | null) => Promise<Response | null>;

const name = /^[a-z][a-z0-9_.-]{0,127}$/;
const store = new Map<string, ResourceOperationGrant[]>();

function keyOf(grant: ResourceGrantSelector): string {
  return [
    grant.principal_id,
    grant.resource_type,
    grant.operation,
    grant.target,
    grant.scope,
    grant.container_type,
  ].join('\u0000');
}

function seed(): ResourceOperationGrant[] {
  const admin = mockPrincipals[0]?.id ?? '';
  const person = mockPrincipals[1]?.id ?? admin;
  const seeded: ResourceOperationGrant[] = [
    {
      principal_id: admin,
      resource_type: 'user',
      operation: 'create',
      target: 'collection',
      scope: 'target',
      container_type: '',
      external_ids: [],
      attributes: ['name', 'description'],
    },
    {
      principal_id: person,
      resource_type: 'user',
      operation: 'update',
      target: 'object',
      scope: 'target',
      container_type: '',
      external_ids: ['user-1'],
      attributes: ['name'],
    },
    {
      principal_id: admin,
      resource_type: 'group',
      operation: 'move',
      target: 'object',
      scope: 'destination',
      container_type: 'ou',
      external_ids: ['ou-1'],
      attributes: [],
    },
  ];
  return seeded;
}

function grantsFor(sourceId: string): ResourceOperationGrant[] {
  const current = store.get(sourceId);
  if (current) return current;
  const seeded = seed();
  store.set(sourceId, seeded);
  return seeded;
}

function valid(grant: ResourceOperationGrant): boolean {
  if (!mockPrincipals.some((principal) => principal.id === grant.principal_id)) return false;
  if (!name.test(grant.resource_type) || !name.test(grant.operation)) return false;
  if (grant.scope === 'target') {
    if (grant.container_type !== '') return false;
  } else if (
    grant.target !== 'object' ||
    !name.test(grant.container_type) ||
    grant.attributes.length !== 0
  )
    return false;
  if (grant.target === 'object' && grant.external_ids.length === 0) return false;
  if (grant.target === 'collection' && grant.external_ids.length !== 0) return false;
  return grant.attributes.every((attribute) => attribute.length > 0);
}

/** Источник по имени: право settings.manage, иначе отказ или 404. */
async function sourceFor(guard: Guard, request: Request, sourceName: string) {
  const blocked = await guard(request, 'settings.manage');
  if (blocked) return blocked;
  return sourceByName(sourceName) ?? new HttpResponse('источник не найден', { status: 404 });
}

/** Тело запроса: 400 на не-JSON и на значение, которое не является объектом. */
async function requestObject(request: Request, invalid: string): Promise<object | Response> {
  let body: unknown;
  try {
    body = await request.json();
  } catch {
    return new HttpResponse('некорректный JSON', { status: 400 });
  }
  if (body === null || typeof body !== 'object') return new HttpResponse(invalid, { status: 400 });
  return body;
}

export function resourceGrantHandlers(guard: Guard) {
  const base = '/api/sources/:name/resources/grants';
  return [
    http.get(base, async ({ request, params }) => {
      const scenario = request.headers.get('x-urm-dev-scenario');
      if (scenario === 'grant-forbidden') return new HttpResponse('forbidden', { status: 403 });
      if (scenario === 'grant-empty') return HttpResponse.json([]);
      const source = await sourceFor(guard, request, String(params.name));
      if (source instanceof Response) return source;
      return HttpResponse.json(grantsFor(source.id));
    }),
    http.put(base, async ({ request, params }) => {
      const source = await sourceFor(guard, request, String(params.name));
      if (source instanceof Response) return source;
      const body = await requestObject(request, 'некорректное правило');
      if (body instanceof Response) return body;
      const grant = body as ResourceOperationGrant;
      if (!valid(grant)) return new HttpResponse('некорректное правило', { status: 400 });
      const grants = grantsFor(source.id);
      const index = grants.findIndex((entry) => keyOf(entry) === keyOf(grant));
      if (index === -1) grants.push(grant);
      else grants[index] = grant;
      return new HttpResponse(null, { status: 204 });
    }),
    http.delete(base, async ({ request, params }) => {
      const source = await sourceFor(guard, request, String(params.name));
      if (source instanceof Response) return source;
      const body = await requestObject(request, 'некорректный селектор');
      if (body instanceof Response) return body;
      const selector = body as ResourceGrantSelector;
      const grants = grantsFor(source.id);
      const index = grants.findIndex((entry) => keyOf(entry) === keyOf(selector));
      if (index !== -1) grants.splice(index, 1);
      return new HttpResponse(null, { status: 204 });
    }),
  ];
}
