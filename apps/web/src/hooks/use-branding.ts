import { useQuery } from '@tanstack/react-query';
import { api } from '@/api';

export function useBranding() {
  return useQuery({ queryKey: ['branding'], queryFn: api.getBranding, staleTime: 60_000 });
}
