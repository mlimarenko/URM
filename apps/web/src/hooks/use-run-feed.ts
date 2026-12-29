import { useQuery } from '@tanstack/react-query';
import { api } from '@/api';
import { failuresInWindow, RUN_FEED_LIMIT } from '@/lib/dashboard-metrics';

export const failureSearch = { status: 'failed', window: 'overview' } as const;

export function useRunFeed(enabled: boolean) {
  return useQuery({
    queryKey: ['runs', 'overview', RUN_FEED_LIMIT],
    queryFn: async () => {
      const page = await api.listRuns({ limit: RUN_FEED_LIMIT });
      return { ...page, failures: failuresInWindow(page.items, Date.now(), RUN_FEED_LIMIT) };
    },
    enabled,
    staleTime: 8000,
    refetchInterval: 8000,
  });
}
