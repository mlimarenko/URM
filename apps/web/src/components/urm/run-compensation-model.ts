import type { RunStatus, RunStep } from '@/api';

/**
 * Исход отката по фактическому журналу: `restored` — записанная успешная
 * компенсация, `failed` — записанный отказ, `unconfirmed` — записи нет или она
 * не завершена. Отсутствие записи не доказывает необратимость, поэтому такой
 * шаг никогда не выдаётся за успех.
 */
export type CompensationOutcome = 'restored' | 'failed' | 'unconfirmed';

export type CompensationReason =
  | 'compensation-failed'
  | 'compensation-pending'
  | 'no-compensation'
  | 'execution-failed'
  | 'execution-unfinished';

interface CompensationEntry {
  nodeId: string;
  name: string;
  outcome: CompensationOutcome;
  reason: CompensationReason | null;
  /** Записанный журналом текст отказа компенсации; у остальных исходов `null`. */
  detail: string | null;
}

export interface CompensationSummary {
  entries: CompensationEntry[];
  restored: number;
  failed: number;
  unconfirmed: number;
}

function compensationEntry(nodeId: string, name: string, undo: RunStep): CompensationEntry {
  if (undo.status === 'succeeded')
    return { nodeId, name, outcome: 'restored', reason: null, detail: null };
  if (undo.status === 'failed')
    return {
      nodeId,
      name,
      outcome: 'failed',
      reason: 'compensation-failed',
      detail: undo.detail,
    };
  return { nodeId, name, outcome: 'unconfirmed', reason: 'compensation-pending', detail: null };
}

/**
 * Сопоставляет шаги исполнения (`node_id`) с записями фазы `compensation`.
 * Компенсируются только успешно выполненные действия, поэтому упавший шаг не
 * выдаётся за отменённый: его неизвестный эффект остаётся отдельной записью, а
 * записанный исход undo при наличии сохраняется рядом и никогда не теряется.
 * Терминальный запуск с незакрытой попыткой исполнения тоже не доказывает исход.
 */
function unconfirmedEntry(step: RunStep, reason: CompensationReason): CompensationEntry {
  return { nodeId: step.node_id, name: step.name, outcome: 'unconfirmed', reason, detail: null };
}

/** Попытка без закрытия: пока запуск идёт, судить не о чем. */
function runningStepEntries(step: RunStep, runStatus: RunStatus): CompensationEntry[] {
  if (runStatus === 'running') return [];
  return [unconfirmedEntry(step, 'execution-unfinished')];
}

/** Закрытый шаг: записанный undo сохраняется рядом с неизвестным эффектом. */
function completedStepEntries(step: RunStep, undo: RunStep | undefined): CompensationEntry[] {
  if (step.status === 'failed') {
    const failed = unconfirmedEntry(step, 'execution-failed');
    return undo ? [failed, compensationEntry(step.node_id, step.name, undo)] : [failed];
  }
  return undo
    ? [compensationEntry(step.node_id, step.name, undo)]
    : [unconfirmedEntry(step, 'no-compensation')];
}

export function compensationSummary(
  steps: readonly RunStep[],
  runStatus: RunStatus,
): CompensationSummary {
  const undoByNode = new Map<string, RunStep>();
  for (const step of steps) {
    if (step.phase === 'compensation') undoByNode.set(step.node_id, step);
  }
  const entries: CompensationEntry[] = [];
  const matched = new Set<string>();
  for (const step of steps) {
    if (step.phase !== 'execution' || matched.has(step.node_id)) continue;
    if (step.status === 'planned') continue;
    if (step.status === 'running') {
      entries.push(...runningStepEntries(step, runStatus));
      continue;
    }
    const undo = undoByNode.get(step.node_id);
    if (undo) matched.add(step.node_id);
    entries.push(...completedStepEntries(step, undo));
  }
  // Запись компенсации без шага исполнения в журнале тоже остаётся видимой.
  for (const [nodeId, undo] of undoByNode) {
    if (!matched.has(nodeId)) entries.push(compensationEntry(nodeId, undo.name, undo));
  }
  return {
    entries,
    restored: entries.filter((entry) => entry.outcome === 'restored').length,
    failed: entries.filter((entry) => entry.outcome === 'failed').length,
    unconfirmed: entries.filter((entry) => entry.outcome === 'unconfirmed').length,
  };
}
