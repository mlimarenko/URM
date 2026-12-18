import { Button } from '@/components/ui/button';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { Activity, useEffect, useRef, useState } from 'react';
import { ChevronRight } from 'lucide-react';
import type { RunStep, RunStatus } from '@/api';
import { compensationStatusLabel, stepStatusLabel } from '@/lib/vocabulary';
import { useLanguage } from '@/i18n/context';
import { useText } from '@/i18n/messages';
import { formatDateTime, formatDuration } from '@/lib/format';
import { KeyValues, Mono, Pill, type Tone } from './primitives';
import { StepLogPanel } from './step-log-panel';
import { ToolResultPanel } from './tool-result-panel';
import { cn } from '@/lib/utils';
import { stepAttemptSelection } from './run-timeline-model';

const TONE: Partial<Record<RunStep['status'], Tone>> = {
  planned: 'unknown',
  running: 'brand',
  succeeded: 'ok',
  failed: 'danger',
};

const DOT: Record<Tone, string> = {
  ok: 'bg-ok ring-ok/15',
  brand: 'bg-primary ring-primary/15',
  danger: 'bg-danger ring-danger/15',
  unknown: 'bg-unknown ring-unknown/15',
  warn: 'bg-warn ring-warn/15',
  neutral: 'bg-muted-foreground ring-border',
};

function toneTextClass(tone: Tone): string {
  if (tone === 'danger') return 'text-danger';
  if (tone === 'ok') return 'text-ok';
  return 'text-muted-foreground';
}

function Payload({ title, value }: Readonly<{ title: string; value: unknown }>) {
  return (
    <div className="min-w-0 flex-1 basis-56">
      <p className="text-xs font-medium text-muted-foreground">{title}</p>
      <div className="mt-1 max-h-48 overflow-auto rounded-md border border-border bg-muted/30 p-2 scrollbar-thin">
        <KeyValues value={value} />
      </div>
    </div>
  );
}

function StepStatus({
  status,
  phase,
  unknownOutcome,
}: Readonly<{ status: RunStep['status']; phase: RunStep['phase']; unknownOutcome: boolean }>) {
  const { language } = useLanguage();
  const t = useText();
  const label = (() => {
    if (phase === 'compensation') {
      return unknownOutcome
        ? t('runCompensationUnconfirmed')
        : compensationStatusLabel(status, language);
    }
    return unknownOutcome ? t('stepOutcomeUnknown') : stepStatusLabel(status, language);
  })();
  return (
    <span className={cn('shrink-0 text-sm', toneTextClass(TONE[status] ?? 'unknown'))}>
      {label}
    </span>
  );
}

function StepDetail({ step }: Readonly<{ step: Pick<RunStep, 'detail' | 'inputs' | 'outputs'> }>) {
  const t = useText();
  return (
    <details className="min-w-0 rounded-md border border-border px-3 py-2 text-sm">
      <summary className="min-h-8 cursor-pointer content-center focus-visible:outline-2 focus-visible:outline-ring">
        {t('runTechnicalDetails')}
      </summary>
      {step.detail ? (
        <p className="whitespace-pre-wrap text-sm leading-relaxed [overflow-wrap:anywhere]">
          {step.detail}
        </p>
      ) : null}
      <div className="mt-2 flex flex-wrap gap-4">
        {step.inputs ? <Payload title={t('timelineInputs')} value={step.inputs} /> : null}
        {step.outputs ? <Payload title={t('timelineOutputs')} value={step.outputs} /> : null}
        {!step.inputs && !step.outputs ? <Mono>{t('timelineNotRun')}</Mono> : null}
      </div>
    </details>
  );
}

function StepPhase({ phase }: Readonly<{ phase: RunStep['phase'] }>) {
  const t = useText();
  const compensation = phase === 'compensation';
  return (
    <Pill tone={compensation ? 'warn' : 'neutral'}>
      {t(compensation ? 'stepPhaseCompensation' : 'stepPhaseExecution')}
    </Pill>
  );
}

function StepRow({
  runId,
  runStatus,
  step,
  last,
  cleaned,
  focusRequestKey,
}: Readonly<{
  runId: string;
  runStatus: RunStatus;
  step: RunStep;
  last: boolean;
  cleaned: boolean;
  focusRequestKey: string | null;
}>) {
  const [open, setOpen] = useState(false);
  const [visited, setVisited] = useState(false);
  const [prevFocusKey, setPrevFocusKey] = useState<string | null>(null);
  const [attemptOverride, setAttemptOverride] = useState<number | null>(null);
  const rowRef = useRef<HTMLDivElement>(null);
  if (focusRequestKey !== prevFocusKey) {
    setPrevFocusKey(focusRequestKey);
    if (focusRequestKey === step.node_id) {
      setVisited(true);
      setOpen(true);
    }
  }
  useEffect(() => {
    if (focusRequestKey === step.node_id && rowRef.current) {
      const target = rowRef.current;
      if (typeof (target as { scrollIntoView?: unknown }).scrollIntoView === 'function') {
        target.scrollIntoView({ block: 'nearest' });
      }
    }
  }, [focusRequestKey, step.node_id]);
  const t = useText();
  const { ordinals, attempt } = stepAttemptSelection(step, attemptOverride);
  const unknownOutcome = step.status === 'running' && runStatus !== 'running';
  const tone = unknownOutcome ? 'unknown' : (TONE[step.status] ?? 'unknown');
  const detailId = `step-${step.id}`;

  return (
    <div ref={rowRef} className="relative flex gap-3 pb-4">
      {last ? null : <span className="absolute left-[5px] top-4 h-full w-px bg-border" />}
      <span
        className={cn(
          'z-10 mt-1.5 size-3 shrink-0 rounded-full ring-4',
          DOT[tone],
          step.status === 'running' && !unknownOutcome && 'animate-pulse',
        )}
      />
      <div className="min-w-0 flex-1">
        <Button
          variant="ghost"
          size="sm"
          onClick={() => {
            setVisited(true);
            setOpen((value) => !value);
          }}
          aria-expanded={open}
          aria-controls={detailId}
          className="h-auto w-full flex-wrap justify-start gap-2 whitespace-normal px-1 text-left hover:bg-muted/50"
        >
          <span className="min-w-0 break-words text-sm font-medium text-foreground">
            {step.name}
          </span>
          <StepPhase phase={step.phase} />
          <StepStatus phase={step.phase} status={step.status} unknownOutcome={unknownOutcome} />
          <ChevronRight
            className={cn(
              'ml-auto size-3.5 shrink-0 text-muted-foreground transition-transform',
              open && 'rotate-90',
            )}
          />
        </Button>
        <div className="flex flex-col gap-1 px-1 pt-1 text-sm leading-relaxed">
          <p className="text-muted-foreground">
            {formatDateTime(step.started_at)}
            {step.finished_at ? ` · ${formatDuration(step.started_at, step.finished_at)}` : ''}
          </p>
          {step.status === 'failed' ? (
            <p className="leading-relaxed">
              {t(step.phase === 'compensation' ? 'stepCompensationFailureHint' : 'stepFailureHint')}
            </p>
          ) : null}
        </div>
        {visited ? (
          <Activity mode={open ? 'visible' : 'hidden'}>
            <StepAttemptDetails
              runId={runId}
              runStatus={runStatus}
              step={step}
              cleaned={cleaned}
              attempt={attempt}
              ordinals={ordinals}
              onAttemptChange={setAttemptOverride}
            />
          </Activity>
        ) : null}
      </div>
    </div>
  );
}

function StepAttemptDetails({
  runId,
  runStatus,
  step,
  attempt,
  ordinals,
  onAttemptChange,
  cleaned,
}: Readonly<{
  runId: string;
  runStatus: RunStatus;
  step: RunStep;
  attempt: number | null;
  ordinals: number[];
  onAttemptChange: (attempt: number) => void;
  cleaned: boolean;
}>) {
  const t = useText();
  return (
    <section id={`step-${step.id}`} className="mt-2 flex min-w-0 flex-col gap-2">
      {attempt !== null && ordinals.length > 0 ? (
        <Select
          value={String(attempt)}
          onValueChange={(value) => {
            onAttemptChange(Number(value));
          }}
        >
          <SelectTrigger className="w-full sm:w-64" aria-label={t('stepAttemptLabel')}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {ordinals.map((ordinal) => (
              <SelectItem key={ordinal} value={String(ordinal)}>
                {t('stepAttemptNumber', {
                  n: String(ordinal),
                })}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      ) : null}
      <StepMetadata step={step} runStatus={runStatus} attempt={attempt} cleaned={cleaned} />
      <StepAttemptPayload
        runId={runId}
        runStatus={runStatus}
        step={step}
        attempt={attempt}
        cleaned={cleaned}
      />
    </section>
  );
}

function StepAttemptPayload({
  runId,
  runStatus,
  step,
  attempt,
  cleaned,
}: Readonly<{
  runId: string;
  runStatus: RunStatus;
  step: RunStep;
  attempt: number | null;
  cleaned: boolean;
}>) {
  const t = useText();
  if (cleaned) return <p className="text-xs text-muted-foreground">{t('runDataCleaned')}</p>;
  if (attempt === null)
    return <p className="text-xs text-muted-foreground">{t('stepJournalEmpty')}</p>;
  const metadata = step.attempts.find((item) => item.attempt === attempt);
  const terminal =
    runStatus !== 'running' || metadata?.status !== 'running' || attempt !== step.attempt;
  return (
    <>
      <StepLogPanel
        key={`${step.id}:${String(attempt)}`}
        runId={runId}
        stepId={step.id}
        attempt={attempt}
        stepStatus={metadata?.status ?? step.status}
        terminal={terminal}
      />
      {metadata?.status !== 'planned' ? (
        <ToolResultPanel
          key={`tools:${step.id}:${String(attempt)}`}
          runId={runId}
          runStatus={runStatus}
          stepId={step.id}
          stepName={step.name}
          attempt={attempt}
        />
      ) : null}
    </>
  );
}

function StepMetadata({
  step,
  runStatus,
  attempt,
  cleaned,
}: Readonly<{ step: RunStep; runStatus: RunStatus; attempt: number | null; cleaned: boolean }>) {
  const t = useText();
  const metadata = step.attempts.find((item) => item.attempt === attempt);
  if (!metadata) return null;
  return (
    <>
      <div className="flex flex-wrap items-center gap-2">
        <Mono>
          {metadata.max_attempts === null
            ? t('stepHumanAttempt', {
                attempt: String(metadata.attempt),
              })
            : t('stepAttemptOf', {
                attempt: String(metadata.attempt),
                max: String(metadata.max_attempts),
              })}
        </Mono>
        <StepStatus
          status={metadata.status}
          phase={step.phase}
          unknownOutcome={
            metadata.status === 'running' && (runStatus !== 'running' || attempt !== step.attempt)
          }
        />
      </div>
      <p className="text-sm text-muted-foreground">
        {formatDateTime(metadata.started_at)}
        {metadata.finished_at
          ? ` · ${formatDuration(metadata.started_at, metadata.finished_at)}`
          : ''}
      </p>
      {!cleaned ? <StepDetail step={metadata} /> : null}
    </>
  );
}

export function RunTimeline({
  runId,
  runStatus,
  steps,
  cleaned = false,
  selectedNodeId = null,
}: Readonly<{
  runId: string;
  runStatus: RunStatus;
  steps: RunStep[];
  cleaned?: boolean;
  selectedNodeId?: string | null;
}>) {
  const t = useText();
  if (!steps.length) {
    return <p className="px-4 py-6 text-sm text-muted-foreground">{t('timelineEmpty')}</p>;
  }
  return (
    <div data-testid="run-timeline" className="p-4">
      {steps.map((step, index) => (
        <StepRow
          key={step.id}
          runId={runId}
          runStatus={runStatus}
          step={step}
          cleaned={cleaned}
          focusRequestKey={selectedNodeId}
          last={index === steps.length - 1}
        />
      ))}
    </div>
  );
}
