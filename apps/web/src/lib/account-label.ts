import type { Account } from '@/api';
import { directoryLabel } from './directory-label';

const UUID_TEXT = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export function humanText(value: unknown): string | undefined {
  if (typeof value !== 'string') return undefined;
  const trimmed = value.trim();
  if (!trimmed || UUID_TEXT.test(trimmed)) return undefined;
  return trimmed;
}

export function accountLoginLabel(account: Partial<Account>): string | undefined {
  const attributes = account.attributes ?? {};
  for (const candidate of [
    attributes.login,
    attributes.mail,
    account.locator_dn,
    account.external_id,
  ]) {
    const value = humanText(candidate);
    if (!value) continue;
    const label = humanText(directoryLabel(null, value));
    if (label) return label;
  }
  return undefined;
}
