import { useCallback, useMemo, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { api, type Permission } from '@/api';
import { SessionContext } from './use-session';

export function SessionProvider({ children }: Readonly<{ children: ReactNode }>) {
  const query = useQuery({
    queryKey: ['auth', 'me'],
    queryFn: api.getMe,
    retry: false,
    staleTime: 60_000,
  });
  const me = query.data ?? null;
  const can = useCallback(
    (permission: Permission | Permission[]) => {
      if (!me) return false;
      const list = Array.isArray(permission) ? permission : [permission];
      return list.some((right) => me.permissions.includes(right));
    },
    [me],
  );
  const value = useMemo(() => ({ me, query, can }), [me, query, can]);

  return <SessionContext.Provider value={value}>{children}</SessionContext.Provider>;
}
