import type { KnownResourcePlanLimitation } from '@/api/resource-plan-limitations';
import { useText, type MessageKey } from '@/i18n/messages';

const limitationMessages: Record<KnownResourcePlanLimitation, MessageKey> = {
  external_writer_race: 'batchExternalRace',
  destination_parent_metadata: 'batchDestinationParentMetadata',
};

/** One warning list for every plan surface: single editor, batch, and future
 * direct consumers. Unknown limitations never reach this component. */
export function ResourcePlanLimitations({
  limitations,
}: Readonly<{ limitations: readonly KnownResourcePlanLimitation[] }>) {
  const t = useText();
  if (!limitations.length)
    return <span className="text-muted-foreground">{t('batchNoLimitations')}</span>;
  return (
    <ul className="flex flex-col gap-1">
      {limitations.map((limitation) => (
        <li key={limitation}>{t(limitationMessages[limitation])}</li>
      ))}
    </ul>
  );
}
