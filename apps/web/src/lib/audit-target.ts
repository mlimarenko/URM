import type { AuditEvent } from '@/api';

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export type AuditTarget =
  | { kind: 'actor'; label: string; full: string }
  | { kind: 'person' | 'run'; id: string; label: string; full: string }
  | { kind: 'process'; name: string; label: string; full: string }
  | { kind: 'text'; label: string; full: string };

function shortId(value: string): string {
  return `${value.slice(0, 8)}…`;
}

/**
 * Цель события без голого UUID в основном тексте: собственная учётка актора —
 * его имя; человек, запуск и процесс — ссылка на их страницу; остальные
 * идентификаторы сокращаются, полный остаётся в подсказке.
 */
function compactId(value: string): string {
  return UUID.test(value) ? shortId(value) : value;
}

/** Расписания и версии адресуются «процесс/идентификатор»: ссылка — на процесс. */
function processTarget(target: string): AuditTarget | null {
  const [name = '', rest] = target.split('/', 2);
  if (!name) return null;
  const label = rest ? `${name} · ${compactId(rest)}` : name;
  return { kind: 'process', name, label, full: target };
}

export function auditTarget(event: Pick<AuditEvent, 'action' | 'target' | 'actor'>): AuditTarget {
  const { action, target, actor } = event;
  if (actor?.subject === target) {
    return { kind: 'actor', label: actor.display_name, full: target };
  }
  if (UUID.test(target)) {
    if (action.startsWith('person.')) {
      return { kind: 'person', id: target, label: shortId(target), full: target };
    }
    if (action.startsWith('run.')) {
      return { kind: 'run', id: target, label: shortId(target), full: target };
    }
    return { kind: 'text', label: shortId(target), full: target };
  }
  const process = action.startsWith('template.') ? processTarget(target) : null;
  return process ?? { kind: 'text', label: target, full: target };
}
