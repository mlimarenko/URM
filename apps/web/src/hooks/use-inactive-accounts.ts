import { useQuery } from '@tanstack/react-query';
import { api } from '@/api';
import { DEFAULT_PAGE_SIZE } from '@/lib/pagination';

export const INACTIVITY_DAYS = 90;

export function useInactiveAccounts(
  enabled: boolean,
  options: {
    days?: number | undefined;
    never?: boolean | undefined;
    filters?: string | undefined;
    page?: number | undefined;
    pageSize?: number | undefined;
  } = {},
) {
  const limit = options.pageSize ?? DEFAULT_PAGE_SIZE;
  const query = {
    days: options.days ?? INACTIVITY_DAYS,
    never_logged_in: options.never ?? false,
    filters: options.filters,
    limit,
    offset: ((options.page ?? 1) - 1) * limit,
  };
  return useQuery({
    queryKey: ['reports', 'dead-accounts', query],
    queryFn: () => api.reportDeadAccounts(query),
    enabled,
  });
}
