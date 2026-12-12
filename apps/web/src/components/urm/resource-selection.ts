import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { api, ApiError, type ResourceRef, type ResourceTypeSpec, type Source } from '@/api';

import { isResourceRef, sameRef } from '@/lib/resource-identity';

/** A selection is made only from a page whose refs match the requested collection. */
export function useResourcePage(
  source: Source | undefined,
  type: ResourceTypeSpec | undefined,
  search: string,
  cursor: string | null,
  enabled = true,
) {
  return useQuery({
    queryKey: ['resource', 'list', source?.id, type?.name, search, cursor],
    enabled: enabled && !!source && !!type?.read.list,
    retry: false,
    retryOnMount: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    queryFn: async ({ signal }) => {
      if (!source || !type) throw new Error('Missing resource collection');
      const ticket = await api.readResource(
        source.name,
        {
          kind: 'list',
          source_id: source.id,
          resource_type: type.name,
          query: search || null,
          cursor,
        },
        signal,
      );
      if (ticket.status !== 'succeeded' || !ticket.result || !('items' in ticket.result)) {
        const code = ticket.error?.code ?? 'invalid_provider_response';
        throw new ApiError(code === 'permission_denied' ? 403 : 500, '', code);
      }
      if (
        ticket.result.items.some(
          ({ ref }) =>
            !isResourceRef(ref) || ref.source_id !== source.id || ref.resource_type !== type.name,
        )
      )
        throw new ApiError(500, '', 'identity_mismatch');
      return ticket.result;
    },
  });
}

export interface ResourceSelection {
  refs: readonly ResourceRef[];
  toggle: (ref: ResourceRef) => void;
  clear: () => void;
}

export function useResourceSelection(): ResourceSelection {
  const [refs, setRefs] = useState<ResourceRef[]>([]);
  return {
    refs,
    toggle: (ref) => {
      setRefs((previous) =>
        previous.some((item) => sameRef(item, ref))
          ? previous.filter((item) => !sameRef(item, ref))
          : [...previous, { ...ref }],
      );
    },
    clear: () => {
      setRefs([]);
    },
  };
}
