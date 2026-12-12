import { useQuery } from '@tanstack/react-query';
import { api } from '@/api';
import { useSession } from '@/hooks/use-session';

/**
 * Источники доставки `notify.smtp`. Их чтение разрешено правом
 * `sources.manage`, поэтому запрос выключен без этого права; список уже
 * отфильтрован по виду.
 */
export function useSmtpSources(enabled: boolean) {
  const { can } = useSession();
  return useQuery({
    queryKey: ['sources'],
    queryFn: api.listSources,
    enabled: enabled && can('sources.manage'),
    select: (sources) => sources.filter((source) => source.kind === 'notify.smtp'),
  });
}
