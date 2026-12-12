import { createContext, useContext } from 'react';
import type { UseQueryResult } from '@tanstack/react-query';
import type { Me, Permission } from '@/api';

export interface SessionValue {
  me: Me | null;
  query: UseQueryResult<Me>;
  can: (permission: Permission | Permission[]) => boolean;
}

export const SessionContext = createContext<SessionValue | null>(null);

export function useSession(): SessionValue {
  const value = useContext(SessionContext);
  if (!value) throw new Error('useSession вызван вне SessionProvider');
  return value;
}
