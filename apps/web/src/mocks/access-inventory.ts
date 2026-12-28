import { parseTableFilters, matchesTableFilter } from '@/lib/table-filters';
import type { AccessEntry, AccessGrant } from '@/api';
import { accounts, grants, groupById, noticeLeadDays, personById, sourceById } from './db';

const observedAt = new Date(Date.now() - 60_000).toISOString();

function inView(entry: AccessEntry, view: string): boolean {
  const grant = entry.grant;
  switch (view) {
    case 'history':
      return Boolean(grant && (Boolean(grant.revoked_at) || grant.state === 'expired'));
    case 'approaching': {
      const lead = grant ? noticeLeadDays(grant) : null;
      return Boolean(
        grant?.expires_at &&
        !grant.revoked_at &&
        lead !== null &&
        Date.parse(grant.expires_at) > Date.now() &&
        Date.parse(grant.expires_at) - lead * 86_400_000 <= Date.now(),
      );
    }
    case 'attention':
      return (
        entry.active_grant_count > 1 ||
        Boolean(entry.account_absent_since) ||
        Boolean(
          grant &&
          (grant.write_in_flight ||
            Boolean(grant.apply_error) ||
            Boolean(grant.remove_error) ||
            grant.state === 'expired' ||
            (grant.ownership === 'unknown' && grant.apply_state !== 'pending')),
        )
      );
    default:
      return (
        entry.observed ||
        Boolean(
          grant &&
          (!grant.revoked_at ||
            grant.write_in_flight ||
            (grant.ownership !== 'unknown' && !grant.membership_removed_at)),
        )
      );
  }
}

export function matchesAccessSearch(entry: AccessEntry, term: string): boolean {
  return [
    entry.person_name,
    entry.account_name,
    entry.source_name,
    entry.group_name,
    entry.group_external_id,
    entry.account_external_id,
    entry.group_locator_dn,
    entry.account_locator_dn,
  ]
    .filter((value): value is string => value !== null)
    .join(' ')
    .toLocaleLowerCase()
    .includes(term.toLocaleLowerCase());
}

/** Development fixtures only; integration tests exercise the API's SQL projection. */
export function mockAccessInventory(url: URL): AccessEntry[] {
  const byAccount = new Map<string, AccessGrant[]>();
  for (const grant of grants) {
    const existing = byAccount.get(grant.account_id);
    if (existing) existing.push(grant);
    else byAccount.set(grant.account_id, [grant]);
  }
  const view = url.searchParams.get('view') ?? 'all';
  const personId = url.searchParams.get('person_id');
  const sourceId = url.searchParams.get('source_id');
  const term = (url.searchParams.get('q') ?? '').toLocaleLowerCase();
  const filters = parseTableFilters(url.searchParams.get('filters'));
  const result: AccessEntry[] = [];
  for (const account of accounts) {
    if (
      !account.person_id ||
      (personId && personId !== account.person_id) ||
      (sourceId && sourceId !== account.source_id)
    )
      continue;
    result.push(
      ...accountEntries(account, byAccount.get(account.id) ?? [], view).filter((entry) => {
        const dates = {
          observed: entry.observed_at,
          granted: entry.grant?.granted_at,
          revoked: entry.grant?.revoked_at,
          term: entry.grant?.expires_at,
        };
        return (
          Object.entries(dates).every(
            ([key, date]) => !filters[key] || matchesTableFilter(date, filters[key], 'date'),
          ) &&
          inView(entry, view) &&
          (!term || matchesAccessSearch(entry, term))
        );
      }),
    );
  }
  return result.sort(
    (left, right) =>
      left.source_name.localeCompare(right.source_name) ||
      left.person_name.localeCompare(right.person_name) ||
      left.group_name.localeCompare(right.group_name),
  );
}

function selectedGrants(
  history: AccessGrant[],
  active: AccessGrant[],
  view: string,
): (AccessGrant | null)[] {
  if (view === 'history')
    return history.filter((item) => Boolean(item.revoked_at) || item.state === 'expired');
  return [
    active[0] ??
      history.find(
        (item) =>
          item.write_in_flight || (item.ownership !== 'unknown' && !item.membership_removed_at),
      ) ??
      null,
  ];
}

function accountEntries(
  account: (typeof accounts)[number],
  accountGrants: AccessGrant[],
  view: string,
): AccessEntry[] {
  if (!account.person_id) return [];
  const person = personById(account.person_id);
  const source = sourceById(account.source_id);
  if (!person || !source) return [];
  const result: AccessEntry[] = [];
  const groupIds = new Set([
    ...account.groups.map((group) => group.id),
    ...accountGrants.map((grant) => grant.group_id),
  ]);
  for (const groupId of groupIds) {
    const group = groupById(groupId);
    if (!group) continue;
    const history = accountGrants
      .filter((grant) => grant.group_id === groupId)
      .sort((left, right) => right.granted_at.localeCompare(left.granted_at));
    const active = history.filter((grant) => !grant.revoked_at);
    const selected = selectedGrants(history, active, view);
    for (const grant of selected) {
      const suffix = view === 'history' && grant ? ':' + grant.id : '';
      const entry: AccessEntry = {
        id: `${account.id}:${groupId}${suffix}`,
        person_id: person.id,
        person_name: person.display_name,
        account_id: account.id,
        account_external_id: account.external_id,
        account_locator_dn: account.locator_dn,
        account_name: account.login,
        source_id: source.id,
        source_name: source.name,
        group_id: groupId,
        group_external_id: group.external_id,
        group_locator_dn: group.locator_dn,
        group_name: group.display_name,
        observed: account.groups.some((item) => item.id === groupId),
        observed_at: observedAt,
        account_absent_since: account.absent_since,
        management_available: account.management_available && group.management_available,
        management_unavailable_reason: !account.management_available
          ? 'the source does not allow writes'
          : group.management_unavailable_reason,
        active_grant_count: active.length,
        grant,
      };
      result.push(entry);
    }
  }
  return result;
}
