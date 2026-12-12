import { useQuery } from '@tanstack/react-query';
import type { PrincipalOption } from '@/api';

/** One shared read of auth principals by name or exact ids. The loader owns the
 * endpoint guard; the picker never hardcodes a permission or route. */
export type PrincipalLoader = (
  query: { search?: string; ids?: string; limit: number },
  signal?: AbortSignal,
) => Promise<{ items: readonly PrincipalOption[]; total: number }>;

const HYDRATE_LIMIT = 100;

export function usePrincipalNames(
  ids: readonly string[],
  load: PrincipalLoader,
  namespace: string,
) {
  const requested = [...new Set(ids)].sort((a, b) => a.localeCompare(b)).slice(0, HYDRATE_LIMIT);
  const encoded = requested.join(',');
  const query = useQuery({
    queryKey: [namespace, 'principal-names', encoded],
    queryFn: ({ signal }) => load({ ids: encoded, limit: HYDRATE_LIMIT }, signal),
    enabled: encoded !== '',
    retry: false,
  });
  const names = new Map((query.data?.items ?? []).map((item) => [item.id, item.display_name]));
  return { names, query };
}
