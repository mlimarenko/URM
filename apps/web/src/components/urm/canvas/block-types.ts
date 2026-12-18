import {
  ClipboardList,
  GitBranch,
  GitFork,
  GitMerge,
  Hourglass,
  UserCheck,
  Variable,
  Workflow,
  Zap,
  type LucideIcon,
} from 'lucide-react';
import { createElement } from 'react';
import type { Language } from '@/i18n/context';
import { nodeTypeLabel } from '@/lib/vocabulary';
import type { ProcessNodeType } from './model/types';

/**
 * Единственный реестр типов блоков: иконка, подпись по словарю `nodeTypeLabel`
 * Холст, список, инспектор и палитра читают его, а не свои карты.
 */
interface BlockTypeMeta {
  icon: LucideIcon;
}

const BLOCK_TYPES: Record<ProcessNodeType, BlockTypeMeta> = {
  action: { icon: Zap },
  condition: { icon: GitBranch },
  wait: { icon: Hourglass },
  set: { icon: Variable },
  subflow: { icon: Workflow },
  approval: { icon: UserCheck },
  form: { icon: ClipboardList },
  parallel: { icon: GitFork },
  join: { icon: GitMerge },
};

/** Иконка типа блока; компонент объявлен здесь, а не выбирается при рендере. */
export function BlockTypeIcon({
  type,
  className,
}: Readonly<{ type: ProcessNodeType; className?: string }>) {
  return createElement(BLOCK_TYPES[type].icon, { className, 'aria-hidden': true });
}

export function blockTypeLabel(type: ProcessNodeType, language: Language): string {
  return nodeTypeLabel(type, language);
}

const VALID_BLOCK_TYPES = new Set<ProcessNodeType>(Object.keys(BLOCK_TYPES) as ProcessNodeType[]);

export interface ParsedBlockPayload {
  kind: ProcessNodeType;
  action?: string;
}

/** Parse HTML5 palette drag payload (`{ kind }` or `{ kind, action }`) safely. */
export function parseBlockPayload(raw: string): ParsedBlockPayload | null {
  if (raw === '') return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (parsed !== null && typeof parsed === 'object' && 'kind' in parsed) {
      const value = (parsed as { kind?: unknown; action?: unknown }).kind;
      const action = (parsed as { kind?: unknown; action?: unknown }).action;
      if (typeof value === 'string' && VALID_BLOCK_TYPES.has(value as ProcessNodeType)) {
        return typeof action === 'string' && action !== ''
          ? { kind: value as ProcessNodeType, action }
          : { kind: value as ProcessNodeType };
      }
    }
  } catch {
    // Not JSON — nothing to drop.
  }
  return null;
}
