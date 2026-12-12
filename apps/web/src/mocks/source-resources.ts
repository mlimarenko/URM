import { http, HttpResponse } from 'msw';
import type {
  ResourceFreshness,
  ResourceObject,
  ResourceProviderSpec,
  ResourceReadRequest,
  ResourceReadTicket,
  ResourceTypeSpec,
} from '@/api/resource-types';
import { sourceByName } from './db';

const attributes: ResourceTypeSpec['attributes'] = [
  {
    name: 'related_resources',
    title: 'Related resources',
    value_type: 'reference_list',
    mutation_class: 'ordinary',
    mutable: true,
    nullable: false,
    visibility: 'public',
  },
  {
    name: 'id',
    title: 'ID',
    value_type: 'string',
    mutation_class: 'protected',
    mutable: false,
    nullable: false,
    visibility: 'public',
  },
  {
    name: 'name',
    title: 'Name',
    value_type: 'string',
    mutation_class: 'ordinary',
    mutable: true,
    nullable: false,
    visibility: 'public',
  },
  {
    name: 'description',
    title: 'Description',
    value_type: 'string',
    mutation_class: 'ordinary',
    mutable: true,
    nullable: true,
    visibility: 'public',
  },
  {
    name: 'credential',
    title: 'Credential',
    value_type: 'string',
    mutation_class: 'protected',
    mutable: true,
    nullable: true,
    visibility: 'secret',
  },
  {
    name: 'enabled',
    title: 'Account enabled',
    value_type: 'boolean',
    mutation_class: 'security',
    mutable: true,
    nullable: false,
    visibility: 'public',
  },
];

// Fixture declarations for the demo form only: no plugin implements these
// actions, and the MSW double proves rendering, not provider or backend effects.
function resourceType(name: string, title: string): ResourceTypeSpec {
  const operations: ResourceTypeSpec['operations'] = [
    {
      name: 'create',
      action: 'fixture.resource_create',
      permission: 'sources.manage',
      target: 'collection',
      effect: 'create',
      idempotency: 'safe',
      guarantee: 'create',
      managed_by: 'resource',
      attributes: ['name', 'description', 'credential'],
      expectation_attributes: [],
      secret_attributes: [],
      security_attributes: [],
      destination: 'none',
      destination_effect: 'none',
    },
    {
      name: 'update',
      action: 'fixture.resource_update',
      permission: 'sources.manage',
      target: 'object',
      effect: 'write',
      idempotency: 'safe',
      guarantee: 'observed_precondition',
      managed_by: 'resource',
      attributes: ['name', 'description', 'related_resources'],
      expectation_attributes: [],
      secret_attributes: [],
      security_attributes: [],
      destination: 'none',
      destination_effect: 'none',
    },
  ];
  if (name === 'user')
    operations.push(
      {
        name: 'state',
        action: 'fixture.account_state',
        permission: 'sources.manage',
        target: 'object',
        effect: 'write',
        idempotency: 'provider_key',
        guarantee: 'backend_atomic',
        managed_by: 'resource',
        attributes: [],
        expectation_attributes: [],
        secret_attributes: [],
        security_attributes: ['enabled'],
        destination: 'none',
        destination_effect: 'none',
      },
      {
        name: 'reset',
        action: 'fixture.credential_reset',
        permission: 'sources.manage',
        target: 'object',
        effect: 'write',
        idempotency: 'provider_key',
        guarantee: 'backend_atomic',
        managed_by: 'resource',
        attributes: [],
        expectation_attributes: [],
        secret_attributes: ['credential'],
        security_attributes: [],
        destination: 'none',
        destination_effect: 'none',
      },
    );
  else
    operations.push({
      name: 'move',
      action: 'fixture.resource_move',
      permission: 'sources.manage',
      target: 'object',
      effect: 'write',
      idempotency: 'provider_key',
      guarantee: 'backend_atomic',
      managed_by: 'resource',
      attributes: [],
      expectation_attributes: [],
      secret_attributes: [],
      security_attributes: [],
      destination: 'required',
      destination_effect: 'operational_metadata',
    });
  operations.push({
    name: 'delete',
    action: 'fixture.resource_delete',
    permission: 'sources.manage',
    target: 'object',
    effect: 'destructive',
    idempotency: 'unsafe',
    guarantee: 'backend_atomic',
    managed_by: 'resource',
    attributes: [],
    expectation_attributes: [],
    secret_attributes: [],
    security_attributes: [],
    destination: 'none',
    destination_effect: 'none',
  });
  return {
    name,
    title,
    identity_attribute: 'id',
    read: { list: true, get: true, search: true },
    attributes,
    operations,
  };
}

export function mockResourceDescriptor(kind: string): ResourceProviderSpec | null {
  if (kind !== 'directory.ldap') return null;
  return {
    version: 1,
    probe: true,
    types: [
      resourceType('user', 'Users'),
      resourceType('group', 'Groups'),
      resourceType('ou', 'Organizational units'),
    ],
  };
}

function freshness(): ResourceFreshness {
  return { origin: 'live', observed_at: new Date().toISOString(), expires_at: null };
}

function mockResourceObjects(sourceId: string, type: string): ResourceObject[] {
  return Array.from({ length: type === 'user' ? 12 : 6 }, (_, index) => {
    const externalId = `${type}-${String(index + 1)}`;
    return {
      ref: { source_id: sourceId, resource_type: type, external_id: externalId },
      attributes: {
        id: externalId,
        name: `${type} ${String(index + 1).padStart(2, '0')}`,
        enabled: index % 2 === 1,
        ...(index === 2
          ? {}
          : { description: index === 1 ? null : `Resource ${String(index + 1)}` }),
      },
      redacted_fields: ['credential'],
      unavailable_fields: index === 2 ? ['description'] : [],
      version: `${type}-version-${String(index + 1)}`,
      freshness: freshness(),
      supported_operations:
        type === 'user' ? ['update', 'state', 'reset', 'delete'] : ['update', 'move', 'delete'],
    };
  });
}

type MockGuard = (request: Request, required: string | string[] | null) => Promise<Response | null>;
interface ReadState {
  sourceName: string;
  ticket: ResourceReadTicket;
  result: ResourceReadTicket['result'];
  error: ResourceReadTicket['error'];
  reads: number;
}
const reads = new Map<string, ReadState>();

export function mockResourceObservation(id: string): ResourceObject | null {
  const ticket = reads.get(id)?.ticket;
  return ticket?.status === 'succeeded' && ticket.result && 'ref' in ticket.result
    ? ticket.result
    : null;
}

function listOutcome(
  body: Extract<ResourceReadRequest, { kind: 'list' }>,
  objects: ResourceObject[],
): Pick<ReadState, 'result' | 'error'> {
  const query = body.query?.trim().toLowerCase();
  if (query)
    objects = objects.filter((item) =>
      Object.values(item.attributes).some(
        (value) => typeof value === 'string' && value.toLowerCase().includes(query),
      ),
    );
  const offset = body.cursor?.startsWith('page:') ? Number(body.cursor.slice(5)) : 0;
  if (
    (body.cursor && !body.cursor.startsWith('page:')) ||
    !Number.isSafeInteger(offset) ||
    offset < 0
  ) {
    return { result: null, error: { code: 'invalid_cursor' } };
  }
  const limit = Math.min(body.limit ?? 50, 4);
  return {
    result: {
      items: objects.slice(offset, offset + limit),
      next_cursor: offset + limit < objects.length ? `page:${String(offset + limit)}` : null,
      freshness: freshness(),
    },
    error: null,
  };
}

function readOutcome(
  body: ResourceReadRequest,
  source: NonNullable<ReturnType<typeof sourceByName>>,
  empty: boolean,
): Pick<ReadState, 'result' | 'error'> {
  if (!source.reachable) return { result: null, error: { code: 'unavailable' } };
  const spec = mockResourceDescriptor(source.kind);
  if (!spec) return { result: null, error: { code: 'unsupported' } };
  if (body.kind === 'probe') {
    return body.source_id === source.id
      ? { result: { status: 'ok', freshness: freshness() }, error: null }
      : { result: null, error: { code: 'invalid_request' } };
  }
  const type = body.kind === 'get' ? body.ref.resource_type : body.resource_type;
  const sourceId = body.kind === 'get' ? body.ref.source_id : body.source_id;
  if (sourceId !== source.id || !spec.types.some((item) => item.name === type)) {
    return { result: null, error: { code: 'invalid_request' } };
  }
  const objects = empty ? [] : mockResourceObjects(source.id, type);
  if (body.kind === 'get') {
    const object = objects.find((item) => item.ref.external_id === body.ref.external_id);
    return object
      ? { result: object, error: null }
      : { result: null, error: { code: 'not_found' } };
  }
  return listOutcome(body, objects);
}

function isReadRequest(value: unknown): value is ResourceReadRequest {
  if (!value || typeof value !== 'object' || !('kind' in value)) return false;
  if (value.kind === 'get') {
    return (
      'ref' in value &&
      value.ref !== null &&
      typeof value.ref === 'object' &&
      'source_id' in value.ref &&
      typeof value.ref.source_id === 'string' &&
      'resource_type' in value.ref &&
      typeof value.ref.resource_type === 'string' &&
      'external_id' in value.ref &&
      typeof value.ref.external_id === 'string'
    );
  }
  if (!('source_id' in value) || typeof value.source_id !== 'string') return false;
  if (value.kind === 'probe') return true;
  return (
    value.kind === 'list' &&
    'resource_type' in value &&
    typeof value.resource_type === 'string' &&
    (!('query' in value) || value.query === null || typeof value.query === 'string') &&
    (!('cursor' in value) || value.cursor === null || typeof value.cursor === 'string') &&
    (!('limit' in value) ||
      (typeof value.limit === 'number' && Number.isInteger(value.limit) && value.limit > 0))
  );
}

export function sourceResourceHandlers(guard: MockGuard) {
  return [
    http.post('/api/sources/:name/resources/read', async ({ request, params }) => {
      const blocked = await guard(request, 'sources.manage');
      if (blocked) return blocked;
      const sourceName = String(params.name);
      const source = sourceByName(sourceName);
      if (!source) return HttpResponse.json({ code: 'not_found' }, { status: 404 });
      const body: unknown = await request.json();
      if (!isReadRequest(body)) {
        return HttpResponse.json({ code: 'invalid_request' }, { status: 400 });
      }
      const id = crypto.randomUUID();
      const ticket: ResourceReadTicket = {
        id,
        status: 'queued',
        expires_at: new Date(Date.now() + 30_000).toISOString(),
        result: null,
        error: null,
      };
      const outcome = readOutcome(
        body,
        source,
        request.headers.get('x-urm-dev-scenario') === 'empty',
      );
      reads.set(id, { sourceName, ticket, ...outcome, reads: 0 });
      return HttpResponse.json(ticket, { status: 202 });
    }),
    http.get('/api/sources/:name/resources/reads/:id', async ({ request, params }) => {
      const blocked = await guard(request, 'sources.manage');
      if (blocked) return blocked;
      const state = reads.get(String(params.id));
      if (state?.sourceName !== String(params.name))
        return HttpResponse.json({ code: 'not_found' }, { status: 404 });
      state.reads += 1;
      if (state.ticket.status === 'queued') state.ticket.status = 'running';
      if (state.reads > 1) {
        state.ticket.status = state.error ? 'failed' : 'succeeded';
        state.ticket.result = state.result;
        state.ticket.error = state.error;
      }
      return HttpResponse.json(state.ticket);
    }),
  ];
}
