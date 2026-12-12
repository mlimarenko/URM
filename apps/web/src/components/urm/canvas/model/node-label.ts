import type { Language } from '@/i18n/context';
import { nodeTypeLabel } from '@/lib/vocabulary';
import type { ActionDefinition, ProcessNode } from '@/api';

/** Максимум кодовых точек в `name` — контракт API/воркера. */
export const NODE_NAME_MAX_LENGTH = 160;

const CONTROL_PATTERN = /\p{Cc}/u;

/** Человекочитаемая подпись блока: имя, иначе тип из словаря. */
export function nodeDisplayLabel(
  node: ProcessNode,
  language: Language = 'ru',
  catalog: readonly ActionDefinition[] = [],
): string {
  const description =
    node.type === 'action'
      ? catalog.find((action) => action.name === node.action)?.description?.trim()
      : undefined;
  return node.name ?? (description?.length ? description : nodeTypeLabel(node.type, language));
}

/** Почему поле имени недопустимо; `null` — можно коммитить (в т.ч. очистку). */
export function nodeNameError(draft: string): 'empty' | 'tooLong' | 'control' | null {
  if (draft.length > 0 && draft.trim().length === 0) return 'empty';
  if (Array.from(draft).length > NODE_NAME_MAX_LENGTH) return 'tooLong';
  if (CONTROL_PATTERN.test(draft)) return 'control';
  return null;
}
