import {
  ClipboardList,
  GitBranch,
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
