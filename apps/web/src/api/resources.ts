import { ApiError, request } from './http';
import { RESOURCE_PLAN_LIMITATIONS } from './resource-plan-limitations';
import {
  isResourceErrorCode,
  type PrincipalOptionList,
  type ResourceDestination,
  type ResourceGrantSelector,
  type ResourceOperationGrant,
  type ResourceOperationPlanInput,
  type ResourceOperationTicket,
  type ResourceReadRequest,
  type ResourceReadTicket,
} from './resource-types';
import { documentLanguage, translate } from '@/i18n/messages';
import { z } from 'zod';
import { sameRef } from '@/lib/resource-identity';

const resourceRoot = (name: string) => `/sources/${encodeURIComponent(name)}/resources`;

const expectation = z.discriminatedUnion('kind', [
  z.object({ kind: z.literal('present'), value: z.unknown() }),
  z.object({ kind: z.literal('absent') }),
]);
const preconditions = z.object({
  version: z.string().nullable().optional(),
  expectations: z.record(z.string(), expectation).optional(),
});
const objectRef = z.object({
  source_id: z.string().min(1),
  resource_type: z.string().min(1),
  external_id: z.string().min(1),
});
const destination = z.object({ parent: objectRef, name: z.string().min(1).max(2048) }).nullable();

function sameDestination(
  expected: ResourceDestination | null | undefined,
  actual: ResourceDestination | null,
): boolean {
  return expected
    ? actual !== null && expected.name === actual.name && sameRef(expected.parent, actual.parent)
    : actual === null;
}
const target = z.discriminatedUnion('kind', [
  z.object({ kind: z.literal('object'), ref: objectRef }),
  z.object({ kind: z.literal('collection'), ref: objectRef.omit({ external_id: true }) }),
]);
const guarantee = z.enum([
  'backend_atomic',
  'observed_precondition',
  'create',
  'read_only',
  'access_owner',
]);
const operationTicket = z.object({
  id: z.string().min(1),
  source_id: z.string().min(1),
  status: z.enum(['planned', 'queued', 'running', 'succeeded', 'failed', 'unknown']),
  request: z.object({
    target,
    operation: z.string().min(1),
    required_guarantee: guarantee,
    values: z.record(z.string(), z.unknown()).optional(),
    preconditions: preconditions.optional(),
    destination,
  }),
  plan: z.object({
    guarantee,
    allowed_attributes: z.array(z.string()),
    destination,
    preconditions,
    serialization: z.enum(['urm_object', 'none']),
    limitations: z.array(z.enum(RESOURCE_PLAN_LIMITATIONS)),
    initial_account_state: z.object({ enabled: z.boolean() }).nullable().optional(),
    changes: z.array(
      z.object({
        attribute: z.string(),
        before: z.unknown(),
        after: z.unknown(),
        redacted: z.boolean(),
      }),
    ),
  }),
  result: z
    .object({
      status: z.enum(['applied', 'unchanged']),
      resource: z.unknown().nullable(),
      changed_attributes: z.array(z.string()),
    })
    .nullable(),
  error: z.object({ code: z.string().refine(isResourceErrorCode) }).nullable(),
  temporal_run_id: z.string().nullable(),
});

function parseOperation(value: unknown): ResourceOperationTicket {
  const parsed = operationTicket.safeParse(value);
  if (
    !parsed.success ||
    (parsed.data.result?.resource !== null &&
      parsed.data.result?.resource !== undefined &&
      !validObject(parsed.data.result.resource))
  )
    throw invalidResponse();
  return parsed.data as ResourceOperationTicket;
}

export async function planResourceOperation(
  name: string,
  input: ResourceOperationPlanInput,
): Promise<ResourceOperationTicket> {
  const result = parseOperation(
    await request<unknown>(`${resourceRoot(name)}/operations`, { method: 'POST', body: input }),
  );
  const expected = input.request.target;
  const actual = result.request.target;
  if (
    actual.kind !== expected.kind ||
    actual.ref.source_id !== expected.ref.source_id ||
    actual.ref.resource_type !== expected.ref.resource_type ||
    (actual.kind === 'object' &&
      expected.kind === 'object' &&
      actual.ref.external_id !== expected.ref.external_id) ||
    result.source_id !== expected.ref.source_id ||
    result.request.operation !== input.request.operation ||
    result.plan.guarantee !== input.request.required_guarantee
  )
    throw invalidResponse();
  if (
    !sameDestination(input.request.destination, result.request.destination ?? null) ||
    !sameDestination(input.request.destination, result.plan.destination ?? null)
  )
    throw invalidResponse();
  return result;
}
export async function getResourceOperation(
  name: string,
  id: string,
  signal?: AbortSignal,
): Promise<ResourceOperationTicket> {
  const result = parseOperation(
    await request<unknown>(`${resourceRoot(name)}/operations/${encodeURIComponent(id)}`, {
      ...(signal ? { signal } : {}),
    }),
  );
  if (result.id !== id) throw invalidResponse();
  return result;
}
export async function executeResourceOperation(
  name: string,
  id: string,
): Promise<ResourceOperationTicket> {
  const result = parseOperation(
    await request<unknown>(`${resourceRoot(name)}/operations/${encodeURIComponent(id)}/execute`, {
      method: 'POST',
    }),
  );
  if (result.id !== id) throw invalidResponse();
  return result;
}

const grantName = z.string().regex(/^[a-z][a-z0-9_.-]{0,127}$/);
const grantAttribute = z.string().min(1).max(128);
const grantExternalId = z.string().min(1).max(2048);
const grantTarget = z.enum(['object', 'collection']);
const grantScope = z.enum(['target', 'destination']);
const grantKey = z.object({
  principal_id: z.uuid(),
  resource_type: grantName,
  operation: grantName,
  target: grantTarget,
  scope: grantScope,
  container_type: z.string().max(128),
});

/** One scope key rule: target keeps an empty container, destination is an
 * object-only parent type with no attribute rights. */
function checkGrantKey(
  value: {
    target: z.infer<typeof grantTarget>;
    scope: z.infer<typeof grantScope>;
    container_type: string;
    attributes: string[];
  },
  ctx: z.RefinementCtx,
): void {
  if (value.scope === 'target') {
    if (value.container_type !== '')
      ctx.addIssue({
        code: 'custom',
        message: 'target grant container_type must be empty',
      });
    return;
  }
  if (value.target !== 'object')
    ctx.addIssue({ code: 'custom', message: 'destination grant targets an object' });
  if (!grantName.safeParse(value.container_type).success)
    ctx.addIssue({
      code: 'custom',
      message: 'destination grant needs a container_type',
    });
  if (value.attributes.length !== 0)
    ctx.addIssue({
      code: 'custom',
      message: 'destination grant carries no attributes',
    });
}

const resourceGrantSchema = grantKey
  .extend({
    external_ids: z.array(grantExternalId),
    attributes: z.array(grantAttribute),
  })
  .superRefine((grant, ctx) => {
    checkGrantKey(grant, ctx);
    if (grant.target === 'object' && grant.external_ids.length === 0)
      ctx.addIssue({
        code: 'custom',
        message: 'object grant needs exact external ids',
      });
    if (grant.target === 'collection' && grant.external_ids.length !== 0)
      ctx.addIssue({
        code: 'custom',
        message: 'collection grant carries no external ids',
      });
  });

const grantSelectorSchema = grantKey.superRefine((selector, ctx) => {
  checkGrantKey({ ...selector, attributes: [] }, ctx);
});

function invalidInput(): ApiError {
  return new ApiError(400, translate('apiRequestInvalid', documentLanguage()), 'invalid_request');
}

/** Scope grants for one source; a permission or transport failure never turns
 * into an empty list. */
export async function listResourceGrants(
  name: string,
  signal?: AbortSignal,
): Promise<ResourceOperationGrant[]> {
  const body = await request<unknown>(`${resourceRoot(name)}/grants`, {
    ...(signal ? { signal } : {}),
  });
  const parsed = z.array(resourceGrantSchema).safeParse(body);
  if (!parsed.success) throw invalidResponse();
  return parsed.data;
}

export async function putResourceGrant(name: string, grant: ResourceOperationGrant): Promise<void> {
  const parsed = resourceGrantSchema.safeParse(grant);
  if (!parsed.success) throw invalidInput();
  await request<undefined>(`${resourceRoot(name)}/grants`, {
    method: 'PUT',
    body: parsed.data,
  });
}

export async function deleteResourceGrant(
  name: string,
  selector: ResourceGrantSelector,
): Promise<void> {
  const parsed = grantSelectorSchema.safeParse(selector);
  if (!parsed.success) throw invalidInput();
  await request<undefined>(`${resourceRoot(name)}/grants`, {
    method: 'DELETE',
    body: parsed.data,
  });
}

const principalOption = z.object({
  id: z.uuid(),
  display_name: z.string().min(1),
});
const principalOptionList = z.object({
  items: z.array(principalOption),
  total: z.number().int().nonnegative(),
});

/** The one settings-owned principal picker read: `id` and `display_name` only.
 * The shared query shape is the notification recipient one, not a new one. */
export async function listPrincipalOptions(
  query: { search?: string; ids?: string; limit?: number },
  signal?: AbortSignal,
): Promise<PrincipalOptionList> {
  const parsed = principalOptionList.safeParse(
    await request<unknown>('/settings/principals', { query, ...(signal ? { signal } : {}) }),
  );
  if (!parsed.success) throw invalidResponse();
  return parsed.data;
}

function invalidResponse(): ApiError {
  return new ApiError(
    502,
    translate('apiServerFailed', documentLanguage()),
    'invalid_provider_response',
  );
}

const record = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === 'object' && !Array.isArray(value);
const strings = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every((item) => typeof item === 'string');
const timestamp = (value: unknown): boolean =>
  typeof value === 'string' && Number.isFinite(Date.parse(value));

function validFreshness(value: unknown): boolean {
  return (
    record(value) &&
    ['live', 'snapshot'].includes(String(value.origin)) &&
    timestamp(value.observed_at) &&
    (value.expires_at === null || timestamp(value.expires_at))
  );
}

function validObject(value: unknown): boolean {
  return (
    record(value) &&
    record(value.ref) &&
    typeof value.ref.source_id === 'string' &&
    typeof value.ref.resource_type === 'string' &&
    typeof value.ref.external_id === 'string' &&
    record(value.attributes) &&
    strings(value.redacted_fields) &&
    strings(value.unavailable_fields) &&
    strings(value.supported_operations) &&
    (value.version === null || typeof value.version === 'string') &&
    validFreshness(value.freshness)
  );
}

function validateReadResult(result: Record<string, unknown>): void {
  if ('items' in result) {
    if (
      !Array.isArray(result.items) ||
      !result.items.every(validObject) ||
      !(result.next_cursor === null || typeof result.next_cursor === 'string') ||
      !validFreshness(result.freshness)
    )
      throw invalidResponse();
  } else if ('ref' in result) {
    if (!validObject(result)) throw invalidResponse();
  } else if (result.status !== 'ok' || !validFreshness(result.freshness)) throw invalidResponse();
}

function ticket(value: unknown): ResourceReadTicket {
  if (!record(value) || typeof value.id !== 'string' || !value.id || !timestamp(value.expires_at))
    throw invalidResponse();
  if (value.status === 'queued' || value.status === 'running') {
    if (value.result !== null || value.error !== null) throw invalidResponse();
  } else if (value.status === 'failed') {
    if (value.result !== null || !record(value.error) || !isResourceErrorCode(value.error.code))
      throw invalidResponse();
  } else if (value.status === 'succeeded') {
    if (value.error !== null || !record(value.result)) throw invalidResponse();
    validateReadResult(value.result);
  } else throw invalidResponse();
  return value as unknown as ResourceReadTicket;
}

export const submitResourceRead = async (
  name: string,
  body: ResourceReadRequest,
  signal?: AbortSignal,
) =>
  ticket(
    await request<unknown>(`${resourceRoot(name)}/read`, {
      method: 'POST',
      body,
      ...(signal ? { signal } : {}),
    }),
  );

export const getResourceRead = async (name: string, id: string, signal?: AbortSignal) => {
  const result = ticket(
    await request<unknown>(`${resourceRoot(name)}/reads/${encodeURIComponent(id)}`, {
      ...(signal ? { signal } : {}),
    }),
  );
  if (result.id !== id)
    throw new ApiError(502, translate('apiServerFailed', documentLanguage()), 'identity_mismatch');
  return result;
};

function readDelay(signal?: AbortSignal): Promise<void> {
  signal?.throwIfAborted();
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', abort);
      resolve();
    }, 350);
    function abort() {
      clearTimeout(timer);
      signal?.removeEventListener('abort', abort);
      reject(new DOMException('Read cancelled', 'AbortError'));
    }
    signal?.addEventListener('abort', abort, { once: true });
    if (signal?.aborted) abort();
  });
}

async function pollRead(
  name: string,
  current: ResourceReadTicket,
  deadline: number,
  signal: AbortSignal,
): Promise<ResourceReadTicket> {
  const id = current.id;
  while (current.status === 'queued' || current.status === 'running') {
    if (Date.now() >= deadline) {
      throw new ApiError(504, translate('apiServerFailed', documentLanguage()), 'timeout');
    }
    await readDelay(signal);
    current = await getResourceRead(name, id, signal);
  }
  return current;
}

function validateReadIdentity(current: ResourceReadTicket, body: ResourceReadRequest): void {
  if (current.status !== 'succeeded') return;
  const result = current.result;
  if (body.kind === 'probe' && (!result || !('status' in result))) throw invalidResponse();
  if (
    body.kind === 'list' &&
    (!result ||
      !('items' in result) ||
      result.items.some(
        (item) =>
          item.ref.source_id !== body.source_id || item.ref.resource_type !== body.resource_type,
      ))
  )
    throw invalidResponse();
  if (
    body.kind === 'get' &&
    (!result ||
      !('ref' in result) ||
      result.ref.source_id !== body.ref.source_id ||
      result.ref.resource_type !== body.ref.resource_type ||
      result.ref.external_id !== body.ref.external_id)
  )
    throw invalidResponse();
}

/** Poll the one submitted read identity; retrying a failed ticket is an explicit UI action. */
export async function readResource(
  name: string,
  body: ResourceReadRequest,
  signal?: AbortSignal,
): Promise<ResourceReadTicket> {
  const deadline = Date.now() + 35_000;
  const timeout = AbortSignal.timeout(35_000);
  const bounded = signal ? AbortSignal.any([signal, timeout]) : timeout;
  try {
    const submitted = await submitResourceRead(name, body, bounded);
    const current = await pollRead(name, submitted, deadline, bounded);
    validateReadIdentity(current, body);
    return current;
  } catch (error) {
    if (timeout.aborted && !signal?.aborted)
      throw new ApiError(504, translate('apiServerFailed', documentLanguage()), 'timeout');
    throw error;
  }
}
