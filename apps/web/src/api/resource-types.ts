import type { Components } from './generated/schema';

/** Public resource contracts are generated from the owning Rust API schemas. */
export type ResourceErrorCode = Components['schemas']['ResourceErrorCode'];
export type ResourceRef = Components['schemas']['ResourceRef'];
export type ResourceDestination = Components['schemas']['ResourceDestination'];
export type ResourceLaunchContract = Components['schemas']['ResourceLaunchContract'];
export type ResourceLaunchInput = Components['schemas']['ResourceLaunchInput'];
export type ResourceTarget = Components['schemas']['ResourceTarget'];
export type ResourceExpectation = Components['schemas']['ResourceAttributeExpectation'];
export type ResourceOperationRequest = Components['schemas']['ResourceOperationRequest'];
export type ResourceOperationPlan = Components['schemas']['ResourcePlan'];
export type ResourceOperationTicket = Components['schemas']['OperationTicket'];
export type ResourceOperationPlanInput = Components['schemas']['PlanInput'];
export type ResourceAttributeSpec = Components['schemas']['ResourceAttributeSpec'];
export type ResourceOperationSpec = Components['schemas']['ResourceOperationSpec'];
export type ResourceTypeSpec = Components['schemas']['ResourceTypeSpec'];
export type ResourceProviderSpec = Components['schemas']['ResourceProviderSpec'];
export type ResourceFreshness = Components['schemas']['ResourceFreshness'];
export type ResourceObject = Components['schemas']['ResourceObject'];
export type ResourceReadRequest = Components['schemas']['ResourceReadRequest'];
export type ResourceReadTicket = Components['schemas']['ResourceReadTicket'];
export type GrantTarget = Components['schemas']['GrantTarget'];
export type ResourceOperationGrant = Components['schemas']['ResourceOperationGrant'];
export type ResourceGrantSelector = Components['schemas']['ResourceGrantSelector'];
export type PrincipalOption = Components['schemas']['NotificationRecipient'];
export type PrincipalOptionList = Components['schemas']['NotificationRecipientList'];

const resourceErrorCodes: Record<ResourceErrorCode, true> = {
  unsupported: true,
  invalid_request: true,
  invalid_cursor: true,
  not_found: true,
  permission_denied: true,
  conflict: true,
  invalid_secret: true,
  unavailable: true,
  timeout: true,
  invalid_provider_response: true,
  identity_mismatch: true,
  effect_unknown: true,
};

export function isResourceErrorCode(value: unknown): value is ResourceErrorCode {
  return typeof value === 'string' && Object.hasOwn(resourceErrorCodes, value);
}
