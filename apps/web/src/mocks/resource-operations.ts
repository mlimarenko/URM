// Deterministic demo outcomes, not a simulation of provider or database guarantees:
// user-2 fails, user-4 has an unknown effect; other objects succeed.
import { http, HttpResponse } from 'msw';
import type {
  ResourceAttributeSpec,
  ResourceDestination,
  ResourceExpectation,
  ResourceObject,
  ResourceOperationRequest,
  ResourceOperationSpec,
  ResourceOperationTicket,
  ResourceProviderSpec,
  ResourceTarget,
  ResourceTypeSpec,
} from '@/api/resource-types';
import type {
  ResourceBatchAttempt,
  ResourceBatchItem,
  ResourceBatchRound,
  ResourceBatchTicket,
  ResourceBatchRetryInput,
} from '@/api/resource-batches';
import { sourceByName } from './db';
import { mockResourceDescriptor, mockResourceObservation } from './source-resources';
import { isResourceRef } from '@/lib/resource-identity';

type Guard = (request: Request, required: string | string[] | null) => Promise<Response | null>;
interface Operation {
  source: string;
  ticket: ResourceOperationTicket;
  original: ResourceOperationRequest;
}
interface Batch {
  source: string;
  ticket: ResourceBatchTicket;
  retries: Map<string, string>;
}
const operations = new Map<string, Operation>();
const operationKeys = new Map<string, { fingerprint: string; id: string }>();
const batches = new Map<string, Batch>();
const batchKeys = new Map<string, { fingerprint: string; id: string }>();
const id = () => crypto.randomUUID();
const fail = (code: string, status = 400) => HttpResponse.json({ code }, { status });
const object = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === 'object' && !Array.isArray(value);
const equal = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
function compareNames(a: string, b: string): number {
  const order = a.localeCompare(b);
  if (order) return order;
  if (a < b) return -1;
  if (a > b) return 1;
  return 0;
}

function matchesPublicType(value: unknown, valueType: string): boolean {
  if (valueType === 'reference_list') return Array.isArray(value) && value.every(isResourceRef);
  if (valueType === 'boolean') return typeof value === 'boolean';
  return typeof value === 'string';
}

function safeTarget(target: ResourceTarget): ResourceTarget {
  const { source_id, resource_type } = target.ref;
  return target.kind === 'object'
    ? { kind: 'object', ref: { source_id, resource_type, external_id: target.ref.external_id } }
    : { kind: 'collection', ref: { source_id, resource_type } };
}

function parseRequest(value: unknown): ResourceOperationRequest | null {
  if (
    !object(value) ||
    !object(value.target) ||
    !object(value.target.ref) ||
    (value.target.kind !== 'object' && value.target.kind !== 'collection') ||
    typeof value.target.ref.source_id !== 'string' ||
    typeof value.target.ref.resource_type !== 'string' ||
    (value.target.kind === 'object' && typeof value.target.ref.external_id !== 'string') ||
    typeof value.operation !== 'string' ||
    typeof value.required_guarantee !== 'string' ||
    (value.values !== undefined && !object(value.values)) ||
    (value.preconditions !== undefined && !object(value.preconditions)) ||
    (value.destination != null && !object(value.destination))
  )
    return null;
  return value as unknown as ResourceOperationRequest;
}

interface OperationPlan {
  descriptor: ResourceProviderSpec | null;
  spec: ResourceTypeSpec;
  operation: ResourceOperationSpec;
}

type AttributeChannel = 'security' | 'secret' | 'ordinary';

type AttributePlan =
  | { status: 'invalid' }
  | { status: 'unchanged' }
  | { status: 'change'; before: unknown; after: unknown };

type Preconditions = NonNullable<ResourceOperationRequest['preconditions']>;

function resolveOperation(
  descriptor: ResourceProviderSpec | null,
  request: ResourceOperationRequest,
): OperationPlan | null {
  const spec = descriptor?.types.find((type) => type.name === request.target.ref.resource_type);
  const operation = spec?.operations.find(
    (entry) =>
      entry.name === request.operation &&
      entry.target === request.target.kind &&
      entry.guarantee === request.required_guarantee,
  );
  if (!spec || !operation) return null;
  return { descriptor, spec, operation };
}

function attributeChannel(operation: ResourceOperationSpec, name: string): AttributeChannel | null {
  if (operation.security_attributes.includes(name)) return 'security';
  if (operation.secret_attributes.includes(name)) return 'secret';
  if (operation.attributes.includes(name)) return 'ordinary';
  return null;
}

/** An object target needs its captured observation; a collection cannot carry one. */
function observationMatchesTarget(
  observation: ResourceObject | null,
  target: ResourceTarget,
  observationId: string | null,
): boolean {
  if (target.kind === 'object') return observation !== null && equal(observation.ref, target.ref);
  return observationId === null;
}

function plannedDestination(
  operation: ResourceOperationSpec,
  request: ResourceOperationRequest,
  descriptor: ResourceProviderSpec | null,
): { destination: ResourceDestination | null; valid: boolean } {
  const requested = request.destination;
  if (operation.destination !== 'required') return { destination: null, valid: requested == null };
  const parent = requested?.parent;
  if (!requested || !parent) return { destination: null, valid: false };
  const wellFormed =
    typeof parent.source_id === 'string' &&
    typeof parent.resource_type === 'string' &&
    typeof parent.external_id === 'string' &&
    typeof requested.name === 'string' &&
    requested.name.trim() !== '' &&
    requested.name.length <= 2048;
  const supported =
    parent.source_id === request.target.ref.source_id &&
    Boolean(
      descriptor?.types.some((entry) => entry.name === parent.resource_type && entry.read.get),
    );
  if (!wellFormed || !supported) return { destination: null, valid: false };
  return {
    destination: {
      parent: {
        source_id: parent.source_id,
        resource_type: parent.resource_type,
        external_id: parent.external_id,
      },
      name: requested.name,
    },
    valid: true,
  };
}

function parseExpectation(value: unknown): ResourceExpectation | null {
  if (!object(value)) return null;
  if (value.kind === 'absent') return { kind: 'absent' };
  if (value.kind === 'present' && Object.hasOwn(value, 'value')) {
    return { kind: 'present', value: value.value };
  }
  return null;
}

function parseExpectations(
  preconditions: Preconditions,
  fields: Map<string, ResourceAttributeSpec>,
): Record<string, ResourceExpectation> | null {
  const raw: unknown = preconditions.expectations ?? {};
  if (preconditions.version != null && typeof preconditions.version !== 'string') return null;
  if (!object(raw)) return null;
  if (Object.keys(raw).some((name) => fields.get(name)?.visibility !== 'public')) return null;
  const expectations: Record<string, ResourceExpectation> = {};
  for (const [name, expectation] of Object.entries(raw)) {
    const parsed = parseExpectation(expectation);
    if (!parsed) return null;
    expectations[name] = parsed;
  }
  return expectations;
}

function expectationHolds(
  observation: ResourceObject,
  name: string,
  expectation: ResourceExpectation,
): boolean {
  if (observation.redacted_fields.includes(name)) return false;
  if (observation.unavailable_fields.includes(name)) return false;
  const present = Object.hasOwn(observation.attributes, name);
  if (expectation.kind === 'absent') return !present;
  return present && equal(expectation.value, observation.attributes[name]);
}

function observedPreconditionsHold(
  preconditions: Preconditions,
  expectations: Record<string, ResourceExpectation>,
  observation: ResourceObject | null,
  values: Record<string, unknown>,
  operation: ResourceOperationSpec,
): boolean {
  if (!observation) return false;
  if (!Object.keys(values).length) return false;
  const declared = Object.keys(expectations).sort(compareNames);
  const required = [...new Set([...Object.keys(values), ...operation.expectation_attributes])].sort(
    compareNames,
  );
  if (!equal(declared, required)) return false;
  if (preconditions.version != null && preconditions.version !== observation.version) return false;
  return declared.every((name) => {
    const expectation = expectations[name];
    return expectation !== undefined && expectationHolds(observation, name, expectation);
  });
}

function preconditionsAccepted(
  request: ResourceOperationRequest,
  preconditions: Preconditions,
  expectations: Record<string, ResourceExpectation>,
  observation: ResourceObject | null,
  values: Record<string, unknown>,
  operation: ResourceOperationSpec,
): boolean {
  const declared = Object.keys(expectations);
  if (request.required_guarantee === 'observed_precondition') {
    return observedPreconditionsHold(preconditions, expectations, observation, values, operation);
  }
  if (request.required_guarantee === 'backend_atomic') {
    return Boolean(preconditions.version) && declared.length === 0;
  }
  return preconditions.version == null && declared.length === 0;
}

function isSecretReferenceValue(value: unknown): boolean {
  return (
    typeof value === 'string' && value.startsWith('secret://') && Boolean(value.slice(9).trim())
  );
}

function channelRejects(
  attribute: ResourceAttributeSpec,
  channel: AttributeChannel,
  operation: ResourceOperationSpec,
): boolean {
  if (!attribute.mutable) return true;
  if (
    channel === 'ordinary' &&
    operation.guarantee !== 'create' &&
    attribute.mutation_class !== 'ordinary'
  )
    return true;
  if (channel === 'secret' && attribute.visibility !== 'secret') return true;
  return channel === 'security' && attribute.mutation_class !== 'security';
}

function valueRejects(
  attribute: ResourceAttributeSpec,
  channel: AttributeChannel,
  value: unknown,
): boolean {
  if (attribute.visibility === 'secret' && !isSecretReferenceValue(value)) return true;
  if (channel === 'security' && typeof value === 'string' && value.includes('secret://'))
    return true;
  return (
    attribute.visibility === 'public' &&
    !(value === null && attribute.nullable) &&
    !matchesPublicType(value, attribute.value_type)
  );
}

function observationRejects(
  attribute: ResourceAttributeSpec,
  observation: ResourceObject | null,
  name: string,
): boolean {
  if (attribute.visibility !== 'public' || !observation) return false;
  return (
    observation.unavailable_fields.includes(name) || observation.redacted_fields.includes(name)
  );
}

function planAttribute(
  attribute: ResourceAttributeSpec,
  channel: AttributeChannel,
  operation: ResourceOperationSpec,
  value: unknown,
  observation: ResourceObject | null,
  name: string,
): AttributePlan {
  if (channelRejects(attribute, channel, operation)) return { status: 'invalid' };
  if (valueRejects(attribute, channel, value)) return { status: 'invalid' };
  if (observationRejects(attribute, observation, name)) return { status: 'invalid' };
  const redacted = attribute.visibility !== 'public';
  const before = observation?.attributes[name] ?? null;
  if (
    !redacted &&
    observation &&
    Object.hasOwn(observation.attributes, name) &&
    equal(before, value)
  )
    return { status: 'unchanged' };
  return { status: 'change', before: redacted ? null : before, after: redacted ? null : value };
}

function planAttributes(
  fields: Map<string, ResourceAttributeSpec>,
  values: Record<string, unknown>,
  operation: ResourceOperationSpec,
  observation: ResourceObject | null,
  channelOf: (name: string) => AttributeChannel | null,
): {
  safeValues: Record<string, unknown>;
  changes: ResourceOperationTicket['plan']['changes'];
} | null {
  const safeValues: Record<string, unknown> = {};
  const changes: ResourceOperationTicket['plan']['changes'] = [];
  for (const [name, value] of Object.entries(values)) {
    const attribute = fields.get(name);
    const channel = channelOf(name);
    if (!attribute || !channel) return null;
    const planned = planAttribute(attribute, channel, operation, value, observation, name);
    if (planned.status === 'invalid') return null;
    const redacted = attribute.visibility !== 'public';
    safeValues[name] = redacted ? null : value;
    if (planned.status === 'change') {
      changes.push({ attribute: name, before: planned.before, after: planned.after, redacted });
    }
  }
  return { safeValues, changes };
}

function serializationMode(guarantee: ResourceOperationSpec['guarantee']): 'urm_object' | 'none' {
  return guarantee === 'backend_atomic' || guarantee === 'observed_precondition'
    ? 'urm_object'
    : 'none';
}

function planLimitations(
  operation: ResourceOperationSpec,
): ResourceOperationTicket['plan']['limitations'] {
  const limitations: ResourceOperationTicket['plan']['limitations'] = [];
  if (operation.guarantee === 'observed_precondition') limitations.push('external_writer_race');
  if (operation.destination_effect === 'operational_metadata')
    limitations.push('destination_parent_metadata');
  return limitations;
}

function operationTicket(
  plan: OperationPlan,
  sourceId: string,
  request: ResourceOperationRequest,
  destination: ResourceDestination | null,
  preconditions: Preconditions,
  expectations: Record<string, ResourceExpectation>,
  planned: {
    safeValues: Record<string, unknown>;
    changes: ResourceOperationTicket['plan']['changes'];
  },
): ResourceOperationTicket {
  const { operation } = plan;
  const declaredExpectations = { version: preconditions.version ?? null, expectations };
  return {
    id: id(),
    source_id: sourceId,
    status: 'planned',
    request: {
      target: safeTarget(request.target),
      operation: request.operation,
      required_guarantee: request.required_guarantee,
      values: planned.safeValues,
      preconditions: declaredExpectations,
      destination,
    },
    plan: {
      guarantee: operation.guarantee,
      allowed_attributes: [
        ...operation.attributes,
        ...operation.secret_attributes,
        ...operation.security_attributes,
      ],
      destination,
      preconditions: declaredExpectations,
      serialization: serializationMode(operation.guarantee),
      limitations: planLimitations(operation),
      changes: planned.changes,
    },
    result: null,
    error: null,
    temporal_run_id: null,
  };
}

function createPlan(
  sourceName: string,
  request: ResourceOperationRequest,
  observationId: string | null,
): Operation | null {
  const source = sourceByName(sourceName);
  if (source?.id !== request.target.ref.source_id) return null;
  const plan = resolveOperation(mockResourceDescriptor(source.kind), request);
  if (!plan) return null;
  const { operation, spec } = plan;
  const observation = observationId ? mockResourceObservation(observationId) : null;
  if (!observationMatchesTarget(observation, request.target, observationId)) return null;
  const fields = new Map(spec.attributes.map((attribute) => [attribute.name, attribute]));
  const values = request.values ?? {};
  const channelOf = (name: string) => attributeChannel(operation, name);
  if (Object.keys(values).some((name) => !channelOf(name))) return null;
  const target = plannedDestination(operation, request, plan.descriptor);
  if (!target.valid) return null;
  const preconditions = request.preconditions ?? {};
  const expectations = parseExpectations(preconditions, fields);
  if (!expectations) return null;
  if (
    !preconditionsAccepted(request, preconditions, expectations, observation, values, operation)
  ) {
    return null;
  }
  const planned = planAttributes(fields, values, operation, observation, channelOf);
  if (!planned) return null;
  const ticket = operationTicket(
    plan,
    source.id,
    request,
    target.destination,
    preconditions,
    expectations,
    planned,
  );
  const state = { source: sourceName, ticket, original: structuredClone(request) };
  operations.set(ticket.id, state);
  return state;
}

function progress(op: Operation) {
  const ticket = op.ticket;
  if (ticket.status === 'queued') {
    ticket.status = 'running';
    return;
  }
  if (ticket.status !== 'running') return;
  const target = op.original.target;
  const externalId = target.kind === 'object' ? target.ref.external_id : '';
  if (externalId === 'user-2') {
    ticket.status = 'failed';
    ticket.error = { code: 'conflict' };
    return;
  }
  if (externalId === 'user-4') {
    ticket.status = 'unknown';
    ticket.error = { code: 'effect_unknown' };
    return;
  }
  ticket.status = 'succeeded';
  const reference =
    target.kind === 'object' ? target.ref : { ...target.ref, external_id: `created-${ticket.id}` };
  const observation = target.kind === 'object' ? mockResourceObservationFor(op) : null;
  const attributes: Record<string, unknown> = {
    ...observation?.attributes,
    id: reference.external_id,
  };
  for (const change of ticket.plan.changes)
    if (!change.redacted) attributes[change.attribute] = change.after;
  ticket.result = {
    status: ticket.plan.changes.length ? 'applied' : 'unchanged',
    changed_attributes: ticket.plan.changes.map((c) => c.attribute),
    resource: {
      ref: reference,
      attributes,
      redacted_fields: ['credential'],
      unavailable_fields: observation?.unavailable_fields ?? [],
      version: null,
      freshness: { origin: 'live', observed_at: new Date().toISOString(), expires_at: null },
      supported_operations:
        target.ref.resource_type === 'user'
          ? ['update', 'state', 'reset', 'delete']
          : ['update', 'move', 'delete'],
    },
  };
}

// Captured at planning, not fetched again during execution.
const observations = new Map<string, ReturnType<typeof mockResourceObservation>>();
function mockResourceObservationFor(op: Operation) {
  return observations.get(op.ticket.id) ?? null;
}
function saveObservation(op: Operation, observationId: string | null) {
  observations.set(
    op.ticket.id,
    observationId ? structuredClone(mockResourceObservation(observationId)) : null,
  );
}

function batchView(op: Operation): NonNullable<ResourceBatchAttempt['ticket']> {
  return {
    id: op.ticket.id,
    source_id: op.ticket.source_id,
    source_name: op.source,
    target: op.ticket.request.target,
    operation: op.ticket.request.operation,
    status: op.ticket.status,
    guarantee: op.ticket.plan.guarantee,
    plan: op.ticket.plan,
    result: op.ticket.result,
    error: op.ticket.error,
    temporal_run_id: op.ticket.temporal_run_id,
  };
}

/** Попытка участника раунда в тикете пакета. */
function memberAttempt(batch: Batch, member: ResourceBatchRound['members'][number]) {
  return batch.ticket.items
    .flatMap((item) => item.attempts)
    .find((entry) => entry.id === member.attempt_id);
}

/** Операция, созданная попыткой пакета. */
function operationOf(attempt: ResourceBatchAttempt | undefined) {
  return attempt?.operation_id ? operations.get(attempt.operation_id) : undefined;
}

function syncBatch(batch: Batch) {
  for (const item of batch.ticket.items)
    for (const attempt of item.attempts) {
      const op = operationOf(attempt);
      if (op) attempt.ticket = batchView(op);
    }
}

function admitBatchMembers(
  batch: Batch,
  round: ResourceBatchRound,
  allMembers: ResourceBatchRound['members'],
) {
  let active = allMembers.filter((member) => {
    const status = operationOf(memberAttempt(batch, member))?.ticket.status;
    return (
      member.admission === 'admitted' &&
      (status === 'queued' || status === 'running' || status === 'unknown')
    );
  }).length;
  for (const member of round.members) {
    if (active >= batch.ticket.concurrency) break;
    if (member.admission !== 'pending') continue;
    const attempt = memberAttempt(batch, member);
    const op = operationOf(attempt);
    if (!op) {
      member.admission = 'denied';
      member.denial_code = attempt?.planning_failure ?? 'invalid';
      continue;
    }
    member.admission = 'admitted';
    op.ticket.status = 'queued';
    op.ticket.temporal_run_id = `fixture-${op.ticket.id}`;
    active++;
  }
  if (!active && round.members.every((member) => member.admission !== 'pending'))
    round.state = 'completed';
}

function advanceBatch(batch: Batch) {
  const round = batch.ticket.rounds.at(-1);
  if (!round) return;
  const allMembers = batch.ticket.rounds.flatMap((entry) => entry.members);
  const progressed = new Set<string>();
  for (const member of allMembers) {
    if (member.admission !== 'admitted') continue;
    const op = operationOf(memberAttempt(batch, member));
    if (op && !progressed.has(op.ticket.id)) {
      progressed.add(op.ticket.id);
      progress(op);
    }
  }
  if (round.state === 'confirmed') admitBatchMembers(batch, round, allMembers);
  syncBatch(batch);
}

function seedRecoveryExamples() {
  // Fixed server-side examples survive a demo reload; runtime drafts are never persisted by the UI.
  const source = sourceByName('ldap-branch');
  if (!source) return;
  const operationId = '70242000-0000-4000-8000-000000000001';
  const batchId = '70242000-0000-4000-8000-000000000002';
  const target: ResourceTarget = {
    kind: 'object',
    ref: { source_id: source.id, resource_type: 'user', external_id: 'user-4' },
  };
  const request: ResourceOperationRequest = {
    target,
    operation: 'update',
    required_guarantee: 'observed_precondition',
    values: { description: 'Reviewed update' },
    destination: null,
  };
  const op: Operation = {
    source: source.name,
    original: request,
    ticket: {
      id: operationId,
      source_id: source.id,
      status: 'unknown',
      request,
      plan: {
        guarantee: 'observed_precondition',
        allowed_attributes: ['description'],
        destination: null,
        preconditions: {},
        serialization: 'urm_object',
        limitations: ['external_writer_race'],
        changes: [
          {
            attribute: 'description',
            before: 'Resource 4',
            after: 'Reviewed update',
            redacted: false,
          },
        ],
      },
      result: null,
      error: { code: 'effect_unknown' },
      temporal_run_id: null,
    },
  };
  operations.set(operationId, op);
  batches.set(batchId, {
    source: source.name,
    retries: new Map(),
    ticket: {
      id: batchId,
      source_id: source.id,
      revision: 2,
      concurrency: 1,
      items: [
        {
          id: 'recovery-item',
          ordinal: 0,
          target,
          operation: 'update',
          attempts: [
            {
              id: 'recovery-attempt',
              ordinal: 1,
              operation_id: operationId,
              planning_failure: null,
              ticket: batchView(op),
            },
          ],
        },
      ],
      rounds: [
        {
          id: 'recovery-round',
          ordinal: 1,
          state: 'confirmed',
          members: [
            {
              item_id: 'recovery-item',
              attempt_id: 'recovery-attempt',
              admission: 'admitted',
              denial_code: null,
            },
          ],
        },
      ],
    },
  });
}

interface BatchSelection {
  target: ResourceOperationRequest['target'];
  operation: string;
  op: Operation | null;
}

interface RetryCandidate {
  entry: ResourceBatchRetryInput['items'][number];
  item: ResourceBatchItem | undefined;
}

type BatchAction = 'confirm' | 'stop' | 'retry';

function isBatchAction(value: string): value is BatchAction {
  return value === 'confirm' || value === 'stop' || value === 'retry';
}

function parseBatchBody(
  raw: unknown,
): { idempotencyKey: string; concurrency: number; items: unknown[] } | null {
  if (!object(raw)) return null;
  if (typeof raw.idempotency_key !== 'string' || !raw.idempotency_key) return null;
  if (typeof raw.concurrency !== 'number' || !Number.isInteger(raw.concurrency)) return null;
  if (raw.concurrency < 1 || raw.concurrency > 10) return null;
  if (!Array.isArray(raw.items) || !raw.items.length || raw.items.length > 128) return null;
  return {
    idempotencyKey: raw.idempotency_key,
    concurrency: raw.concurrency,
    items: raw.items,
  };
}

function requestSelection(
  sourceName: string,
  sourceId: string,
  selection: Record<string, unknown>,
): BatchSelection | null {
  const parsed = parseRequest(selection.request);
  if (!parsed) return null;
  if (parsed.target.ref.source_id !== sourceId) return null;
  if (selection.observation_id != null && typeof selection.observation_id !== 'string') return null;
  const observation =
    typeof selection.observation_id === 'string' ? selection.observation_id : null;
  const op = createPlan(sourceName, parsed, observation);
  if (op) saveObservation(op, observation);
  return { target: safeTarget(parsed.target), operation: parsed.operation, op };
}

function ticketSelection(
  sourceName: string,
  sourceId: string,
  selection: Record<string, unknown>,
): BatchSelection | null {
  if (typeof selection.operation_id !== 'string') return null;
  if (typeof selection.operation !== 'string') return null;
  const target = object(selection.target) ? selection.target : null;
  if (!target || !object(target.ref)) return null;
  if (target.ref.source_id !== sourceId) return null;
  if (typeof target.ref.resource_type !== 'string') return null;
  if (target.kind !== 'object' && target.kind !== 'collection') return null;
  if (target.kind === 'object' && typeof target.ref.external_id !== 'string') return null;
  const op = operations.get(selection.operation_id);
  const reusesTicket =
    op?.source === sourceName &&
    equal(op.ticket.request.target, target) &&
    op.ticket.request.operation === selection.operation;
  return {
    target: safeTarget(target as unknown as ResourceTarget),
    operation: selection.operation,
    op: reusesTicket ? op : null,
  };
}

function batchSelection(
  sourceName: string,
  sourceId: string,
  selection: Record<string, unknown>,
): BatchSelection | null {
  if (selection.kind === 'request') return requestSelection(sourceName, sourceId, selection);
  if (selection.kind === 'ticket') return ticketSelection(sourceName, sourceId, selection);
  return null;
}

function batchSelections(
  sourceName: string,
  sourceId: string,
  items: readonly unknown[],
): BatchSelection[] | null {
  const selections: BatchSelection[] = [];
  for (const item of items) {
    if (!object(item)) return null;
    const selection = batchSelection(sourceName, sourceId, item);
    if (!selection) return null;
    selections.push(selection);
  }
  return selections;
}

function batchItems(selections: BatchSelection[]): ResourceBatchItem[] {
  return selections.map((selection, index) => {
    const attempt: ResourceBatchAttempt = {
      id: id(),
      ordinal: 1,
      operation_id: selection.op?.ticket.id ?? null,
      planning_failure: selection.op ? null : 'conflict',
      ticket: selection.op ? batchView(selection.op) : null,
    };
    return {
      id: id(),
      ordinal: index,
      target: selection.target,
      operation: selection.operation,
      attempts: [attempt],
    };
  });
}

function plannedRound(items: ResourceBatchItem[]): ResourceBatchRound {
  return {
    id: id(),
    ordinal: 1,
    state: 'planned',
    members: items.map((item) => {
      const attempt = item.attempts[0];
      if (!attempt) throw new Error('fixture item has no attempt');
      return {
        item_id: item.id,
        attempt_id: attempt.id,
        admission: 'pending',
        denial_code: null,
      };
    }),
  };
}

function retryKey(raw: Record<string, unknown>): string | null {
  if (typeof raw.idempotency_key !== 'string' || !raw.idempotency_key) return null;
  if (!Array.isArray(raw.items) || !raw.items.length) return null;
  return raw.idempotency_key;
}

function parseRetryItems(items: unknown): ResourceBatchRetryInput['items'] | null {
  if (!Array.isArray(items)) return null;
  const retries = items as ResourceBatchRetryInput['items'];
  if (retries.some((entry) => !object(entry) || typeof entry.item_id !== 'string')) return null;
  if (new Set(retries.map((entry) => entry.item_id)).size !== retries.length) return null;
  return retries;
}

function retryCandidates(
  batch: Batch,
  retries: ResourceBatchRetryInput['items'],
): RetryCandidate[] {
  return retries.map((entry) => ({
    entry,
    item: batch.ticket.items.find((item) => item.id === entry.item_id),
  }));
}

function retryUnavailable({ item }: RetryCandidate): boolean {
  if (!item) return true;
  return ['succeeded', 'unknown', 'queued', 'running'].includes(
    item.attempts.at(-1)?.ticket?.status ?? '',
  );
}

function previousMembership(
  batch: Batch,
  attemptId: string,
): ResourceBatchRound['members'][number] | undefined {
  return batch.ticket.rounds
    .flatMap((round) => round.members)
    .findLast((member) => member.attempt_id === attemptId);
}

function resolveRetryOperation(
  batch: Batch,
  entry: ResourceBatchRetryInput['items'][number],
  item: ResourceBatchItem,
  previousAttempt: ResourceBatchAttempt,
): { error: Response } | { operation: Operation } {
  let op = entry.replacement_operation_id
    ? operations.get(entry.replacement_operation_id)
    : undefined;
  if (entry.planning) {
    const parsed = parseRequest(entry.planning.request);
    if (!parsed || !equal(parsed.target, item.target) || parsed.operation !== item.operation) {
      return { error: fail('invalid_request') };
    }
    op = createPlan(batch.source, parsed, entry.planning.observation_id ?? null) ?? undefined;
    if (op) saveObservation(op, entry.planning.observation_id ?? null);
  }
  if (!op && previousAttempt.ticket?.status === 'planned') {
    op = operations.get(previousAttempt.ticket.id);
  }
  if (!op) return { error: fail('conflict', 409) };
  if (op.source !== batch.source) return { error: fail('conflict', 409) };
  if (!equal(op.ticket.request.target, item.target)) return { error: fail('conflict', 409) };
  if (op.ticket.request.operation !== item.operation) return { error: fail('conflict', 409) };
  if (op.ticket.status !== 'planned') return { error: fail('conflict', 409) };
  return { operation: op };
}

function retriedAttempt(
  batch: Batch,
  candidate: RetryCandidate,
): { error: Response } | { item: ResourceBatchItem; attempt: ResourceBatchAttempt } {
  const { entry, item } = candidate;
  if (!item) return { error: fail('not_found', 404) };
  const previousAttempt = item.attempts.at(-1);
  if (!previousAttempt) return { error: fail('conflict', 409) };
  const previousMember = previousMembership(batch, previousAttempt.id);
  if (previousAttempt.ticket?.status === 'planned' && previousMember?.admission === 'admitted') {
    return { error: fail('conflict', 409) };
  }
  const resolved = resolveRetryOperation(batch, entry, item, previousAttempt);
  if ('error' in resolved) return resolved;
  return {
    item,
    attempt: {
      id: id(),
      ordinal: item.attempts.length + 1,
      operation_id: resolved.operation.ticket.id,
      planning_failure: null,
      ticket: batchView(resolved.operation),
    },
  };
}

function retriedRound(
  batch: Batch,
  candidates: RetryCandidate[],
):
  | { error: Response }
  | {
      attempts: { item: ResourceBatchItem; attempt: ResourceBatchAttempt }[];
      members: ResourceBatchRound['members'];
    } {
  const attempts: { item: ResourceBatchItem; attempt: ResourceBatchAttempt }[] = [];
  const members: ResourceBatchRound['members'] = [];
  for (const candidate of candidates) {
    const result = retriedAttempt(batch, candidate);
    if ('error' in result) return result;
    attempts.push(result);
    members.push({
      item_id: result.item.id,
      attempt_id: result.attempt.id,
      admission: 'pending',
      denial_code: null,
    });
  }
  return { attempts, members };
}

function retryBatchAction(batch: Batch, raw: Record<string, unknown>): Response {
  const key = retryKey(raw);
  if (!key) return fail('invalid_request');
  const fingerprint = JSON.stringify(raw);
  const previous = batch.retries.get(key);
  if (previous) {
    return previous === fingerprint
      ? HttpResponse.json(batch.ticket, { status: 201 })
      : fail('conflict', 409);
  }
  if (raw.revision !== batch.ticket.revision) return fail('conflict', 409);
  const retries = parseRetryItems(raw.items);
  if (!retries) return fail('invalid_request');
  const candidates = retryCandidates(batch, retries);
  if (candidates.some(retryUnavailable)) return fail('conflict', 409);
  const round = retriedRound(batch, candidates);
  if ('error' in round) return round.error;
  for (const { item, attempt } of round.attempts) item.attempts.push(attempt);
  batch.ticket.rounds.push({
    id: id(),
    ordinal: batch.ticket.rounds.length + 1,
    state: 'planned',
    members: round.members,
  });
  batch.ticket.revision++;
  batch.retries.set(key, fingerprint);
  return HttpResponse.json(batch.ticket, { status: 201 });
}

function roundAlreadySettled(round: ResourceBatchRound, action: 'confirm' | 'stop'): boolean {
  return action === 'confirm' ? round.state === 'confirmed' : round.state === 'stopped';
}

function roundTransitionConflicts(
  round: ResourceBatchRound,
  action: 'confirm' | 'stop',
  revision: unknown,
  currentRevision: number,
): boolean {
  if (revision !== currentRevision) return true;
  if (action === 'confirm') return round.state !== 'planned';
  return !['planned', 'confirmed'].includes(round.state);
}

function settleBatchRound(
  batch: Batch,
  action: 'confirm' | 'stop',
  raw: Record<string, unknown>,
): Response {
  if (typeof raw.round_id !== 'string') return fail('invalid_request');
  const round = batch.ticket.rounds.find((entry) => entry.id === raw.round_id);
  if (!round) return fail('not_found', 404);
  const status = action === 'confirm' ? 202 : 200;
  if (roundAlreadySettled(round, action)) return HttpResponse.json(batch.ticket, { status });
  if (roundTransitionConflicts(round, action, raw.revision, batch.ticket.revision)) {
    return fail('conflict', 409);
  }
  round.state = action === 'confirm' ? 'confirmed' : 'stopped';
  batch.ticket.revision++;
  if (action === 'confirm') advanceBatch(batch);
  return HttpResponse.json(batch.ticket, { status });
}

export function resourceOperationHandlers(guard: Guard) {
  seedRecoveryExamples();
  const base = '/api/sources/:name/resources';
  return [
    http.post(`${base}/operations`, async ({ request, params }) => {
      const blocked = await guard(request, 'sources.manage');
      if (blocked) return blocked;
      let body: unknown;
      try {
        body = await request.json();
      } catch {
        return fail('invalid_request');
      }
      if (
        !object(body) ||
        typeof body.idempotency_key !== 'string' ||
        !body.idempotency_key ||
        (body.observation_id != null && typeof body.observation_id !== 'string')
      )
        return fail('invalid_request');
      const parsed = parseRequest(body.request);
      if (!parsed) return fail('invalid_request');
      const key = `${String(params.name)}:${body.idempotency_key}`;
      const fingerprint = JSON.stringify({
        request: parsed,
        observation_id: body.observation_id ?? null,
      });
      const previous = operationKeys.get(key);
      if (previous)
        return previous.fingerprint === fingerprint
          ? HttpResponse.json(operations.get(previous.id)?.ticket, { status: 201 })
          : fail('conflict', 409);
      const observation = typeof body.observation_id === 'string' ? body.observation_id : null;
      const op = createPlan(String(params.name), parsed, observation);
      if (!op) return fail('conflict', 409);
      saveObservation(op, observation);
      operationKeys.set(key, { fingerprint, id: op.ticket.id });
      return HttpResponse.json(op.ticket, { status: 201 });
    }),
    http.get(`${base}/operations/:id`, async ({ request, params }) => {
      const blocked = await guard(request, 'sources.manage');
      if (blocked) return blocked;
      const op = operations.get(String(params.id));
      if (op?.source !== String(params.name)) return fail('not_found', 404);
      progress(op);
      return HttpResponse.json(op.ticket);
    }),
    http.post(`${base}/operations/:id/execute`, async ({ request, params }) => {
      const blocked = await guard(request, 'sources.manage');
      if (blocked) return blocked;
      const runBlocked = await guard(request, 'runs.start');
      if (runBlocked) return runBlocked;
      const op = operations.get(String(params.id));
      if (op?.source !== String(params.name)) return fail('not_found', 404);
      if (op.ticket.status === 'planned') {
        op.ticket.status = 'queued';
        op.ticket.temporal_run_id = `fixture-${op.ticket.id}`;
      } else if (op.ticket.status !== 'queued' && op.ticket.status !== 'running')
        return fail('conflict', 409);
      return HttpResponse.json(op.ticket, { status: 202 });
    }),
    http.post(`${base}/batches`, async ({ request, params }) => {
      const blocked = await guard(request, 'sources.manage');
      if (blocked) return blocked;
      let raw: unknown;
      try {
        raw = await request.json();
      } catch {
        return fail('invalid_request');
      }
      const body = parseBatchBody(raw);
      if (!body) return fail('invalid_request');
      const sourceName = String(params.name);
      const source = sourceByName(sourceName);
      if (!source) return fail('not_found', 404);
      const key = `${sourceName}:${body.idempotencyKey}`;
      const fingerprint = JSON.stringify(raw);
      const prior = batchKeys.get(key);
      if (prior)
        return prior.fingerprint === fingerprint
          ? HttpResponse.json(batches.get(prior.id)?.ticket, { status: 201 })
          : fail('conflict', 409);
      const selections = batchSelections(sourceName, source.id, body.items);
      if (!selections) return fail('invalid_request');
      const items = batchItems(selections);
      const ticket: ResourceBatchTicket = {
        id: id(),
        source_id: source.id,
        revision: 1,
        concurrency: body.concurrency,
        items,
        rounds: [plannedRound(items)],
      };
      batches.set(ticket.id, { source: sourceName, ticket, retries: new Map<string, string>() });
      batchKeys.set(key, { fingerprint, id: ticket.id });
      return HttpResponse.json(ticket, { status: 201 });
    }),
    http.get(`${base}/batches/:id`, async ({ request, params }) => {
      const blocked = await guard(request, 'sources.manage');
      if (blocked) return blocked;
      const batch = batches.get(String(params.id));
      if (batch?.source !== String(params.name)) return fail('not_found', 404);
      const before = JSON.stringify(batch.ticket);
      advanceBatch(batch);
      if (before !== JSON.stringify(batch.ticket)) batch.ticket.revision++;
      return HttpResponse.json(batch.ticket);
    }),
    http.post(`${base}/batches/:id/:action`, async ({ request, params }) => {
      const action = String(params.action);
      if (!isBatchAction(action)) return fail('not_found', 404);
      const blocked = await guard(request, 'sources.manage');
      if (blocked) return blocked;
      if (action === 'confirm') {
        const runBlocked = await guard(request, 'runs.start');
        if (runBlocked) return runBlocked;
      }
      const batch = batches.get(String(params.id));
      if (batch?.source !== String(params.name)) return fail('not_found', 404);
      let raw: unknown;
      try {
        raw = await request.json();
      } catch {
        return fail('invalid_request');
      }
      if (!object(raw) || typeof raw.revision !== 'number') return fail('invalid_request');
      if (action === 'retry') return retryBatchAction(batch, raw);
      return settleBatchRound(batch, action, raw);
    }),
  ];
}
