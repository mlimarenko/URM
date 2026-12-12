import { useCallback, useEffect, useMemo, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { api, ApiError, type Permission } from '@/api';
import { applyConsentIdentity } from '@/telemetry/consent';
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

  // Telemetry consent belongs to the authenticated principal, so the store is
  // told about every settled identity change. A signed-out state (including the
  // 401 that ends a session) reads only the browser-local key.
  let identity: 'pending' | 'account' | 'anonymous' | 'failure' = 'failure';
  if (query.isPending) identity = 'pending';
  else if (query.isSuccess) identity = me ? 'account' : 'anonymous';
  else if (query.error instanceof ApiError && query.error.status === 401) identity = 'anonymous';
  const subject = identity === 'account' ? me?.subject : undefined;
  useEffect(() => {
    if (identity === 'account' && subject) {
      applyConsentIdentity({ kind: 'account', subject });
    } else if (identity === 'anonymous') {
      applyConsentIdentity({ kind: 'anonymous' });
    } else if (identity === 'failure') {
      applyConsentIdentity({ kind: 'failure' });
    } else {
      applyConsentIdentity({ kind: 'pending' });
    }
  }, [identity, subject]);

  return <SessionContext.Provider value={value}>{children}</SessionContext.Provider>;
}
