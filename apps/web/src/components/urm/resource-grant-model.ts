import type {
  GrantTarget,
  ResourceGrantSelector,
  ResourceOperationGrant,
  ResourceOperationSpec,
  ResourceTypeSpec,
} from '@/api';

/**
 * Pure grant-editor model over `provider.resources`.
 *
 * The choices mirror the API's `grant_eligible`: a resource-owned operation
 * grants its own target kind, an access-owned operation grants only an empty
 * attribute set, and a reference-only access action offers object and collection keys. Target
 * attributes are the union of the operation's ordinary, secret and security
 * channels, filtered to names the type really declares as mutable.
 */
export interface TargetGrantChoice {
  resource_type: string;
  operation: string;
  target: GrantTarget;
  attributes: string[];
  /** A reference-only access action; the key names the action, not an operation. */
  reference: boolean;
}

export interface DestinationGrantChoice {
  resource_type: string;
  operation: string;
  /** Declared types with `read.get`; the same type may be a non-self parent. */
  containers: string[];
}

const ACCESS_ACTIONS = new Set(['access.grant', 'access.adopt', 'access.renew', 'access.revoke']);

/** Declaration-time names of one operation across all three writable channels. */
export function targetAttributeChoices(
  type: ResourceTypeSpec,
  operation: ResourceOperationSpec,
): string[] {
  const names = new Set([
    ...operation.attributes,
    ...operation.secret_attributes,
    ...operation.security_attributes,
  ]);
  return [...names].filter((name) =>
    type.attributes.some((attribute) => attribute.name === name && attribute.mutable),
  );
}

/** The API's `managed_access_operation` shape, used only to recognise lawful
 * access-owned operations and reference-only actions. */
function managedAccessOperation(
  types: ResourceTypeSpec[],
  typeName: string,
  action: string,
): ResourceOperationSpec | null {
  if (!ACCESS_ACTIONS.has(action)) return null;
  const matchingTypes = types.filter((type) => type.name === typeName);
  if (matchingTypes.length !== 1) return null;
  const [type] = matchingTypes;
  if (!type) return null;
  const matches = type.operations.filter((operation) => operation.action === action);
  if (matches.length !== 1) return null;
  const [operation] = matches;
  if (
    operation?.target !== 'object' ||
    operation.effect !== 'access' ||
    operation.guarantee !== 'access_owner' ||
    operation.managed_by !== 'access' ||
    operation.attributes.length !== 0 ||
    operation.expectation_attributes.length !== 0 ||
    operation.secret_attributes.length !== 0 ||
    operation.security_attributes.length !== 0 ||
    type.operations.filter((entry) => entry.name === operation.name).length !== 1
  )
    return null;
  return operation;
}

function referenceActions(types: ResourceTypeSpec[]): string[] {
  const actions = new Set<string>();
  for (const type of types)
    for (const operation of type.operations)
      if (managedAccessOperation(types, type.name, operation.action)) actions.add(operation.action);
  return [...actions].sort((left, right) => left.localeCompare(right));
}

/** Lawful target keys of one type: its own operations plus reference reads. */
function typeTargetChoices(
  types: ResourceTypeSpec[],
  references: readonly string[],
  type: ResourceTypeSpec,
  add: (choice: TargetGrantChoice) => void,
): void {
  for (const operation of type.operations) {
    if (managedAccessOperation(types, type.name, operation.action)) {
      add({
        resource_type: type.name,
        operation: operation.name,
        target: 'object',
        attributes: [],
        reference: false,
      });
      continue;
    }
    if (operation.effect === 'access' || operation.action.startsWith('access.')) continue;
    add({
      resource_type: type.name,
      operation: operation.name,
      target: operation.target,
      attributes: targetAttributeChoices(type, operation),
      reference: false,
    });
  }
  if (!type.read.get) return;
  for (const action of references) {
    if (type.operations.some((operation) => operation.name === action)) continue;
    add({
      resource_type: type.name,
      operation: action,
      target: 'object',
      attributes: [],
      reference: true,
    });
    add({
      resource_type: type.name,
      operation: action,
      target: 'collection',
      attributes: [],
      reference: true,
    });
  }
}

/** Every lawful target-grant key, one per type/operation/target kind. */
export function targetGrantChoices(types: ResourceTypeSpec[]): TargetGrantChoice[] {
  const references = referenceActions(types);
  const choices = new Map<string, TargetGrantChoice>();
  const add = (choice: TargetGrantChoice) => {
    const key = `${choice.resource_type}\u0000${choice.operation}\u0000${choice.target}`;
    if (!choices.has(key)) choices.set(key, choice);
  };
  for (const type of types) typeTargetChoices(types, references, type, add);
  return [...choices.values()];
}

/** Destination keys: the object operation itself must declare `required`; the
 * container needs only `read.get` and may equal the object type (not self). */
export function destinationGrantChoices(types: ResourceTypeSpec[]): DestinationGrantChoice[] {
  const containers = types.filter((type) => type.read.get).map((type) => type.name);
  if (!containers.length) return [];
  const choices: DestinationGrantChoice[] = [];
  for (const type of types)
    for (const operation of type.operations)
      if (
        operation.target === 'object' &&
        operation.effect === 'write' &&
        (operation.guarantee === 'backend_atomic' || operation.guarantee === 'observed_write') &&
        operation.managed_by === 'resource' &&
        operation.destination === 'required'
      )
        choices.push({
          resource_type: type.name,
          operation: operation.name,
          containers: [...containers],
        });
  return choices;
}

/** Builds one target-scope grant after checking it against the chosen key. */
export function targetGrant(
  principalId: string,
  choice: TargetGrantChoice,
  target: GrantTarget,
  externalIds: readonly string[],
  attributes: readonly string[],
): ResourceOperationGrant {
  if (target !== choice.target) throw new Error('invalid_request');
  if (choice.reference && attributes.length !== 0) throw new Error('invalid_request');
  if (attributes.some((name) => !choice.attributes.includes(name)))
    throw new Error('invalid_request');
  if (target === 'object' && externalIds.length === 0) throw new Error('invalid_request');
  if (target === 'collection' && externalIds.length !== 0) throw new Error('invalid_request');
  return {
    principal_id: principalId,
    resource_type: choice.resource_type,
    operation: choice.operation,
    target,
    scope: 'target',
    container_type: '',
    external_ids: target === 'object' ? [...externalIds] : [],
    attributes: [...attributes],
  };
}

/** Builds one destination-scope grant for an exact immutable parent identity. */
export function destinationGrant(
  principalId: string,
  choice: DestinationGrantChoice,
  containerType: string,
  parentExternalIds: readonly string[],
): ResourceOperationGrant {
  if (!choice.containers.includes(containerType)) throw new Error('invalid_request');
  if (parentExternalIds.length === 0) throw new Error('invalid_request');
  return {
    principal_id: principalId,
    resource_type: choice.resource_type,
    operation: choice.operation,
    target: 'object',
    scope: 'destination',
    container_type: containerType,
    external_ids: [...parentExternalIds],
    attributes: [],
  };
}

/** The DELETE selector: the same key without `external_ids` and `attributes`. */
export function grantSelector(grant: ResourceOperationGrant): ResourceGrantSelector {
  return {
    principal_id: grant.principal_id,
    resource_type: grant.resource_type,
    operation: grant.operation,
    target: grant.target,
    scope: grant.scope,
    container_type: grant.container_type,
  };
}

/** Stable key for list identity and optimistic removal. */
export function grantKey(grant: ResourceOperationGrant): string {
  return [
    grant.principal_id,
    grant.resource_type,
    grant.operation,
    grant.target,
    grant.scope,
    grant.container_type,
  ].join('\u0000');
}
