import type { Account } from '@/api';

/** Account login for labels, falling back to the account ID when directory data is unavailable. */
export function accountLoginLabel(account: Account): string {
  const attributes = (account.attributes as Record<string, unknown> | undefined) ?? {};
  const login = [attributes.login, attributes.mail, account.external_id].find(
    (value): value is string => typeof value === 'string' && value.length > 0,
  );
  return login ?? account.id;
}
