import type { AccessEntry, AccessGrant, GrantNoticePolicy, PersonDetail } from '@/api';

const ACCOUNT_EXTERNAL_ID = '550e8400-e29b-41d4-a716-446655440001';
const GROUP_EXTERNAL_ID = '550e8400-e29b-41d4-a716-446655440002';

export function accessExpiry(date: Date): string {
  // time::serde::rfc3339 omits fractional trailing zeros; preserve the exact
  // instant while generating the same lexical fixture for strict round trips.
  let timestamp = date.toISOString().slice(0, -1);
  // ISO has exactly three fractional digits; the decimal point bounds this
  // walk to three removals and keeps whole-second zeros intact.
  while (timestamp.endsWith('0')) timestamp = timestamp.slice(0, -1);
  return `${timestamp.endsWith('.') ? timestamp.slice(0, -1) : timestamp}Z`;
}

export const NOTICE_POLICY: GrantNoticePolicy = {
  stages: [
    {
      id: 'earlier',
      timing: { kind: 'before_expiry', offset_seconds: 604800 },
      source_id: '00000000-0000-4000-8000-000000000002',
      recipients: { kind: 'manager' },
      subject: 'Access expires soon',
      body: 'Access for {person_display_name} expires on {expiry}.',
    },
    {
      id: 'later',
      timing: { kind: 'before_expiry', offset_seconds: 259200 },
      source_id: '00000000-0000-4000-8000-000000000002',
      recipients: { kind: 'holder' },
      subject: 'Access expires soon',
      body: 'Your access expires on {expiry}.',
    },
  ],
};

export const OBSERVED_ACCESS: AccessEntry = {
  id: 'account:group',
  person_id: 'person',
  person_name: 'Alex Example',
  account_id: 'account',
  account_name: 'a.example',
  account_external_id: ACCOUNT_EXTERNAL_ID,
  account_locator_dn: 'uid=a.example,ou=People,dc=example,dc=org',
  source_id: '00000000-0000-4000-8000-000000000001',
  source_name: 'LDAP',
  group_id: 'group',
  group_name: 'Developers',
  group_external_id: GROUP_EXTERNAL_ID,
  group_locator_dn: 'cn=developers,ou=Groups,dc=example,dc=org',
  observed: true,
  observed_at: '2026-10-02T10:00:00Z',
  account_absent_since: null,
  management_available: true,
  management_unavailable_reason: null,
  active_grant_count: 0,
  grant: null,
};

export const MANAGED_GRANT: AccessGrant = {
  id: 'grant',
  person_id: 'person',
  account_id: 'account',
  account_locator_dn: OBSERVED_ACCESS.account_locator_dn,
  group_id: 'group',
  group_external_id: OBSERVED_ACCESS.group_external_id,
  group_locator_dn: OBSERVED_ACCESS.group_locator_dn,
  source_id: OBSERVED_ACCESS.source_id,
  source_name: 'LDAP',
  source_allows_writes: true,
  ownership: 'urm',
  write_in_flight: false,
  granted_at: '2026-10-01T10:00:00Z',
  granted_by: null,
  expires_at: null,
  notice_policy: { stages: [] },
  state: 'active',
  apply_state: 'applied',
  applied_at: '2026-10-01T10:05:00Z',
  apply_error: null,
  revoked_at: null,
  revoke_reason: null,
  membership_removed_at: null,
  remove_error: null,
};

export const ACCESS_PERSON: PersonDetail = {
  id: 'person',
  display_name: 'Alex Example',
  primary_source_id: OBSERVED_ACCESS.source_id,
  primary_source_name: 'LDAP',
  created_at: '2026-10-01T00:00:00Z',
  retirement: null,
  accounts: [
    {
      id: 'account',
      source_id: OBSERVED_ACCESS.source_id,
      source_name: 'LDAP',
      external_id: ACCOUNT_EXTERNAL_ID,
      locator_dn: OBSERVED_ACCESS.account_locator_dn,
      attributes: {},
      capabilities: null,
      management_available: true,
      management_unavailable_reason: null,
      absent_since: null,
      groups: [
        {
          id: 'group',
          external_id: GROUP_EXTERNAL_ID,
          locator_dn: OBSERVED_ACCESS.group_locator_dn,
        },
      ],
    },
  ],
};
