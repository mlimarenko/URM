import type {
  ResourceAttributeSpec,
  ResourceDestination,
  ResourceExpectation,
  ResourceObject,
  ResourceOperationRequest,
  ResourceOperationSpec,
  ResourceTarget,
  ResourceTypeSpec,
} from '@/api';
import { isResourceRef } from '@/lib/resource-identity';

/** Declared owner of one writable name: generic values, credential or account security. */
export type ResourceOperationChannel = 'ordinary' | 'secret' | 'security';

export interface ResourceOperationField {
  attribute: ResourceAttributeSpec;
  channel: ResourceOperationChannel;
}

export function isUnavailableResourceField(
  field: ResourceOperationField,
  observation: ResourceObject | undefined,
): boolean {
  return (
    field.attribute.visibility === 'public' &&
    observation !== undefined &&
    (observation.unavailable_fields.includes(field.attribute.name) ||
      observation.redacted_fields.includes(field.attribute.name))
  );
}

const secretPrefix = 'secret://';

/** A credential travels only as an opaque secret reference and never as plaintext. */
function secretReference(value: unknown): string | null {
  if (typeof value !== 'string') return null;
  const name = value.trim();
  return name && !name.includes(secretPrefix) ? `${secretPrefix}${name}` : null;
}

/** A name qualifies for a channel only if that channel can honour the attribute. */
function channelAccepts(
  channel: ResourceOperationChannel,
  attribute: ResourceAttributeSpec,
  type: ResourceTypeSpec,
  operation: ResourceOperationSpec,
  atomicWrite: boolean,
): boolean {
  if (channel === 'ordinary') {
    if (attribute.name === type.identity_attribute) return false;
    if (attribute.mutation_class === 'security') return false;
    if (operation.guarantee === 'create') return true;
    return attribute.mutation_class === 'ordinary' && attribute.visibility === 'public';
  }
  if (channel === 'secret') {
    if (!atomicWrite && operation.guarantee !== 'create') return false;
    return attribute.visibility === 'secret' && attribute.mutation_class === 'protected';
  }
  return (
    atomicWrite && attribute.visibility === 'public' && attribute.mutation_class === 'security'
  );
}

/**
 * One field list for the three declared name sets. A name declared in a channel
 * its attribute cannot honour is dropped instead of relaxed: the API refuses
 * such a descriptor, and the form must not offer the write.
 */
export function resourceOperationFields(
  type: ResourceTypeSpec,
  operation: ResourceOperationSpec,
): ResourceOperationField[] {
  const declared: readonly (readonly [ResourceOperationChannel, string[]])[] = [
    ['ordinary', operation.attributes],
    ['secret', operation.secret_attributes],
    ['security', operation.security_attributes],
  ];
  const atomicWrite =
    (operation.guarantee === 'backend_atomic' || operation.guarantee === 'observed_write') &&
    operation.effect === 'write' &&
    operation.target === 'object';
  const fields: ResourceOperationField[] = [];
  for (const [channel, names] of declared) {
    for (const name of names) {
      if (declared.filter(([, attributes]) => attributes.includes(name)).length !== 1) continue;
      const attribute = type.attributes.find((item) => item.name === name);
      if (!attribute || !attribute.mutable || attribute.visibility === 'redacted') continue;
      if (channelAccepts(channel, attribute, type, operation, atomicWrite))
        fields.push({ attribute, channel });
    }
  }
  return fields;
}

/**
 * The one submit-eligibility fact shared by the form and the request model:
 * a write with declared writable names needs at least one supplied value.
 * A destination-only write declares no names and stays eligible with none.
 */
export function resourceOperationSuppliedState(
  operation: ResourceOperationSpec,
  fields: readonly ResourceOperationField[],
  values: Record<string, unknown>,
): 'not_required' | 'missing' | 'supplied' {
  if (operation.effect !== 'write' || fields.length === 0) return 'not_required';
  return fields.some(
    ({ attribute }) =>
      Object.hasOwn(values, attribute.name) && values[attribute.name] !== undefined,
  )
    ? 'supplied'
    : 'missing';
}

/**
 * One descriptor lookup shared by the plan and confirmation renderers: the
 * plan carries no operation or effect, so its semantics come from the public
 * operation descriptor of the same source type.
 */
export function findResourceOperation(
  types: readonly ResourceTypeSpec[],
  resourceType: string,
  operationName: string,
): ResourceOperationSpec | undefined {
  return types
    .find((type) => type.name === resourceType)
    ?.operations.find((operation) => operation.name === operationName);
}

/** The descriptor's declared effect, never a guess from an empty plan diff. */
export function isDestructiveResourceOperation(operation: ResourceOperationSpec): boolean {
  return operation.effect === 'destructive';
}

function validValue(attribute: ResourceAttributeSpec, value: unknown): boolean {
  if (attribute.visibility === 'secret') return typeof value === 'string' && value.trim() !== '';
  if (value === null) return attribute.nullable;
  switch (attribute.value_type) {
    case 'string':
    case 'datetime':
      return typeof value === 'string';
    case 'integer':
      return typeof value === 'number' && Number.isSafeInteger(value);
    case 'number':
      return typeof value === 'number' && Number.isFinite(value);
    case 'boolean':
      return typeof value === 'boolean';
    case 'string_list':
      return Array.isArray(value) && value.every((item: unknown) => typeof item === 'string');
    case 'reference':
      return isResourceRef(value);
    case 'reference_list':
      return Array.isArray(value) && value.every(isResourceRef);
  }
}

/**
 * Local part of D1/D2/D3/D5: a destination is typed, immutable and same-source.
 * Parent type, self-parent and grant scope stay with the API admission rules.
 */
function freezeDestination(
  target: ResourceTarget,
  operation: ResourceOperationSpec,
  destination: ResourceDestination | null | undefined,
): ResourceDestination | null {
  if (operation.destination !== 'required') {
    if (destination) throw new Error('invalid_request');
    return null;
  }
  if (
    !destination ||
    !isResourceRef(destination.parent) ||
    typeof destination.name !== 'string' ||
    !destination.name.trim() ||
    destination.name.length > 2048
  )
    throw new Error('invalid_request');
  if (destination.parent.source_id !== target.ref.source_id) throw new Error('identity_mismatch');
  return { parent: { ...destination.parent }, name: destination.name };
}

function assertSupportedOperation(
  type: ResourceTypeSpec,
  operation: ResourceOperationSpec,
  target: ResourceTarget,
): void {
  if (
    operation.managed_by !== 'resource' ||
    operation.guarantee === 'access_owner' ||
    operation.effect === 'access' ||
    operation.target !== target.kind ||
    target.ref.resource_type !== type.name
  )
    throw new Error('unsupported');
  if (!type.operations.some((item) => item.name === operation.name)) throw new Error('unsupported');
}

function acceptedValue(field: ResourceOperationField, value: unknown): unknown {
  const { attribute, channel } = field;
  if (attribute.visibility === 'secret') {
    const reference = secretReference(value);
    if (!reference) throw new Error('invalid_secret');
    return reference;
  }
  if (channel === 'security' && typeof value === 'string' && value.includes(secretPrefix))
    throw new Error('invalid_request');
  if (!validValue(attribute, value)) throw new Error('invalid_request');
  return structuredClone(value);
}

function acceptedValues(
  declaredFields: readonly ResourceOperationField[],
  target: ResourceTarget,
  values: Record<string, unknown>,
  observation: ResourceObject | undefined,
): Record<string, unknown> {
  const fields = new Map(declaredFields.map((field) => [field.attribute.name, field]));
  const accepted: Record<string, unknown> = {};
  for (const [name, value] of Object.entries(values)) {
    const field = fields.get(name);
    if (!field) throw new Error('invalid_request');
    if (target.kind === 'object' && isUnavailableResourceField(field, observation))
      throw new Error('unavailable');
    accepted[name] = acceptedValue(field, value);
  }
  return accepted;
}

function expectationValues(
  accepted: Record<string, unknown>,
  operation: ResourceOperationSpec,
  observation: ResourceObject,
  attributes: ReadonlyMap<string, ResourceAttributeSpec>,
): Record<string, ResourceExpectation> {
  const expectations: Record<string, ResourceExpectation> = {};
  for (const name of new Set([...Object.keys(accepted), ...operation.expectation_attributes])) {
    const attribute = attributes.get(name);
    if (
      attribute?.visibility !== 'public' ||
      observation.redacted_fields.includes(name) ||
      observation.unavailable_fields.includes(name)
    )
      throw new Error('unavailable');
    expectations[name] = Object.hasOwn(observation.attributes, name)
      ? { kind: 'present', value: observation.attributes[name] }
      : { kind: 'absent' };
  }
  return expectations;
}

/** Wire preconditions that one captured immutable Get can justify. */
function operationPreconditions(
  operation: ResourceOperationSpec,
  target: ResourceTarget,
  observation: ResourceObject | undefined,
  accepted: Record<string, unknown>,
  attributes: ReadonlyMap<string, ResourceAttributeSpec>,
): NonNullable<ResourceOperationRequest['preconditions']> {
  if (
    target.kind !== 'object' ||
    observation?.freshness.origin !== 'live' ||
    observation.ref.source_id !== target.ref.source_id ||
    observation.ref.resource_type !== target.ref.resource_type ||
    observation.ref.external_id !== target.ref.external_id
  )
    throw new Error('identity_mismatch');
  if (operation.guarantee === 'backend_atomic' || operation.guarantee === 'observed_write') {
    if (observation.version === null) throw new Error('conflict');
    return { version: observation.version, expectations: {} };
  }
  return {
    version: null,
    expectations: expectationValues(accepted, operation, observation, attributes),
  };
}

/** Build only the wire preconditions justified by one captured immutable Get. */
export function buildResourceOperationRequest(
  type: ResourceTypeSpec,
  operation: ResourceOperationSpec,
  target: ResourceTarget,
  values: Record<string, unknown>,
  observation?: ResourceObject,
  destination?: ResourceDestination | null,
): ResourceOperationRequest {
  assertSupportedOperation(type, operation, target);
  const attributes = new Map(type.attributes.map((attribute) => [attribute.name, attribute]));
  const declaredFields = resourceOperationFields(type, operation);
  const accepted = acceptedValues(declaredFields, target, values, observation);
  // A write that declares writable names needs at least one supplied value; a
  // destination-only write with no declared names stays valid. The same fact
  // drives the form's disabled submit, so the UI refuses before the request.
  if (resourceOperationSuppliedState(operation, declaredFields, accepted) === 'missing')
    throw new Error('invalid_request');
  const observed =
    operation.guarantee === 'backend_atomic' ||
    operation.guarantee === 'observed_write' ||
    operation.guarantee === 'observed_precondition';
  return {
    target,
    operation: operation.name,
    required_guarantee: operation.guarantee,
    values: accepted,
    preconditions: observed
      ? operationPreconditions(operation, target, observation, accepted, attributes)
      : { version: null, expectations: {} },
    destination: freezeDestination(target, operation, destination),
  };
}
