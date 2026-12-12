import type { ResourceRef } from '@/api/resource-types';

export function isResourceRef(value: unknown): value is ResourceRef {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
  const ref = value as Record<string, unknown>;
  return (
    Object.keys(ref).length === 3 &&
    ['source_id', 'resource_type', 'external_id'].every(
      (key) => typeof ref[key] === 'string' && ref[key] !== '',
    )
  );
}

export const sameRef = (a: ResourceRef, b: ResourceRef) =>
  a.source_id === b.source_id &&
  a.resource_type === b.resource_type &&
  a.external_id === b.external_id;
