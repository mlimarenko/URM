import type { RunStatus } from '@/api';
import { Mono, Panel, PanelHeader, Pill, type Tone } from '@/components/urm/primitives';
import { useText, type MessageKey } from '@/i18n/messages';
import type {
  CompensationOutcome,
  CompensationReason,
  CompensationSummary,
} from './run-compensation-model';

const TONE: Record<CompensationOutcome, Tone> = {
  restored: 'ok',
  failed: 'danger',
  unconfirmed: 'warn',
};

const OUTCOME_LABEL: Record<CompensationOutcome, MessageKey> = {
  restored: 'runCompensationRestored',
  failed: 'runCompensationFailed',
  unconfirmed: 'runCompensationUnconfirmed',
};

const REASON_LABEL: Record<CompensationReason, MessageKey> = {
  'compensation-failed': 'runCompensationFailedEffect',
  'compensation-pending': 'runCompensationPendingRecord',
  'no-compensation': 'runCompensationNoRecord',
  'execution-failed': 'runCompensationStepFailed',
  'execution-unfinished': 'runCompensationUnfinished',
};

/**
 * Итог остановки: только записи журнала о компенсациях. Панель ничего не
 * обещает о внешних системах и не показывает payload, поэтому остаётся верной
 * и после очистки данных запуска.
 */
export function RunCompensationSummary({
  summary,
  runStatus,
}: Readonly<{ summary: CompensationSummary; runStatus: RunStatus }>) {
  const t = useText();
  return (
    <Panel>
      <PanelHeader
        title={t('runCompensationTitle')}
        subtitle={t('runCompensationCounts', {
          restored: summary.restored,
          failed: summary.failed,
          unconfirmed: summary.unconfirmed,
        })}
      />
      <p className="text-xs text-muted-foreground">{t('runCompensationIntro')}</p>
      {summary.entries.length === 0 ? (
        <p className="mt-3 text-sm text-muted-foreground">
          {t(
            runStatus === 'running'
              ? 'runCompensationEmptyRunning'
              : 'runCompensationEmptyTerminal',
          )}
        </p>
      ) : (
        <ul className="mt-3 flex flex-col divide-y divide-border">
          {summary.entries.map((entry) => (
            <li
              key={`${entry.nodeId}/${entry.reason ?? entry.outcome}`}
              className="flex min-w-0 flex-col gap-1 py-3 first:pt-0 last:pb-0"
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <p className="min-w-0 text-sm font-medium [overflow-wrap:anywhere]">
                  {entry.name} · <Mono>{entry.nodeId}</Mono>
                </p>
                <Pill tone={TONE[entry.outcome]}>{t(OUTCOME_LABEL[entry.outcome])}</Pill>
              </div>
              {entry.reason ? (
                <p className="text-xs text-muted-foreground">{t(REASON_LABEL[entry.reason])}</p>
              ) : null}
              {entry.detail ? (
                <p className="whitespace-pre-wrap text-sm leading-relaxed [overflow-wrap:anywhere]">
                  {entry.detail}
                </p>
              ) : null}
            </li>
          ))}
        </ul>
      )}
    </Panel>
  );
}
