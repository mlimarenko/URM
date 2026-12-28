import { api, ApiError, type Account, type DirectoryGroup } from '@/api';
import { launchFormAnswers } from '@/components/forms/launch-form-model';
import { canGrantToAccount } from '@/lib/access-inventory';
import { directoryLabel } from '@/lib/directory-label';
import { accountLoginLabel, humanText } from '@/lib/account-label';
import type { MessageKey } from '@/i18n/messages';

const processName = 'access-grant';
export interface Choice {
  account: Account;
  group: DirectoryGroup;
}
export function accountLabel(account: Account) {
  const login = accountLoginLabel(account);
  return login ? `${account.source_name} · ${login}` : account.source_name;
}

export function choiceKey({ account, group }: Choice) {
  return `${account.id}:${group.id}`;
}

export function groupLabel(group: DirectoryGroup) {
  const label =
    humanText(group.display_name) ??
    directoryLabel(null, group.locator_dn ?? humanText(group.external_id) ?? null);
  return humanText(label) && !/^[^,=]+=[^,]+,/.test(label) ? label : '—';
}

export function canSelect({ account, group }: Choice) {
  return (
    canGrantToAccount(account) &&
    account.source_id === group.source_id &&
    group.management_available &&
    !account.groups.some(({ id }) => id === group.id)
  );
}

async function checkChoice(
  personId: string,
  choice: Choice,
  expiry: string | undefined,
  form: Awaited<ReturnType<typeof api.getRunForm>>,
) {
  const ids = { person_id: personId, account_id: choice.account.id, group_id: choice.group.id };
  const variables = launchFormAnswers(expiry ? { ...ids, expires_at: expiry } : ids, form.schema);
  if (!variables || !canSelect(choice)) return null;
  const check = await api.checkAccessEligibility({ action: 'access.grant', ...ids });
  if (!check.eligible) return null;
  const validation = await api.preflightTemplate(processName, variables, form.revision);
  return validation.valid && !validation.issues.length ? variables : null;
}

function rejectedResponse(error: unknown): boolean {
  return error instanceof ApiError && error.status >= 400 && error.status < 500;
}

/** An accepted request with an unknown outcome is neither rejected nor safe to replay. */
function grantFailureKey(sent: boolean, error: unknown): MessageKey {
  if (sent && !rejectedResponse(error)) return 'grantRequestUnknown';
  if (error instanceof ApiError && error.status === 409) return 'processLaunchConflict';
  return 'grantNotSent';
}

export async function submitGrantChoice(
  personId: string,
  choice: Choice,
  expiry: string | undefined,
  form: Awaited<ReturnType<typeof api.getRunForm>>,
): Promise<{ status: MessageKey; sent: boolean; requestId?: string }> {
  let sent = false;
  try {
    const variables = await checkChoice(personId, choice, expiry, form);
    if (!variables) return { sent, status: 'grantNotEligible' };
    sent = true;
    const request = await api.runTemplate(processName, variables, form.revision);
    return { sent, status: 'processRequestAccepted', requestId: request.id };
  } catch (error) {
    return { sent, status: grantFailureKey(sent, error) };
  }
}
