import { useQuery } from '@tanstack/react-query';
import { api } from '@/api';
import type { useSession } from '@/hooks/use-session';

export function useSourceCatalog(can: ReturnType<typeof useSession>['can'], name?: string) {
  const sources = useQuery({
    queryKey: ['sources'],
    queryFn: api.listSources,
    enabled: can('sources.manage'),
  });
  const providers = useQuery({
    queryKey: ['providers'],
    queryFn: api.listProviders,
    enabled: can('sources.manage'),
  });
  const source = sources.data?.find((item) => item.name === name);
  return { sources, providers, source };
}
