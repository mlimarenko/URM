import type { RunStep } from '@/api';

export function stepAttemptSelection(step: RunStep, override: number | null) {
  const ordinals = step.attempts.map((item) => item.attempt);
  const latest = ordinals.includes(step.attempt) ? step.attempt : (ordinals.at(-1) ?? null);
  const attempt = override !== null && ordinals.includes(override) ? override : latest;
  return { ordinals, attempt };
}

export function runGraphStatuses(steps: readonly RunStep[]): Record<string, RunStep['status']> {
  const statuses: Record<string, RunStep['status']> = {};
  for (const step of steps) {
    if (step.phase === 'execution') {
      statuses[step.node_id] = step.status;
    }
  }
  return statuses;
}
