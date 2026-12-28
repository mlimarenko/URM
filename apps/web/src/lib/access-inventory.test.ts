import { describe, expect, it } from 'vitest';
import { accessSearch, managementReasonLabel, observationLabel } from './access-inventory';
import { MANAGED_GRANT, OBSERVED_ACCESS } from '@/test/access-fixtures';

describe('access observation and management are independent', () => {
  it('explains when a provider has no managed group descriptor', () => {
    expect(managementReasonLabel('the provider does not advertise managed group access')).toBe(
      'accessReasonProvider',
    );
  });
  it('explains the OpenLDAP transactional opt-in restriction', () => {
    expect(
      managementReasonLabel(
        'OpenLDAP membership writes require transactional opt-in, encryption and explicit parent DNs',
      ),
    ).toBe('accessReasonOpenLdap');
  });
  it('uses the generic fallback for unrelated provider reasons', () => {
    expect(managementReasonLabel('an unrelated provider refusal')).toBe('accessWriteUnavailable');
    expect(managementReasonLabel(null)).toBe('accessWriteUnavailable');
  });
  it('does not convert observed memberships into managed grants', () => {
    expect(observationLabel(OBSERVED_ACCESS)).toBe('accessPresent');
    expect(OBSERVED_ACCESS.grant).toBeNull();
  });
  it('does not present an old snapshot as confirmation of the last action', () => {
    expect(
      observationLabel({
        ...OBSERVED_ACCESS,
        grant: { ...MANAGED_GRANT, applied_at: '2026-10-03T00:00:00Z' },
      }),
    ).toBe('accessUnverified');
    expect(
      observationLabel({
        ...OBSERVED_ACCESS,
        grant: { ...MANAGED_GRANT, membership_removed_at: '2026-10-03T00:00:00Z' },
      }),
    ).toBe('accessUnverified');
  });
  it('distinguishes missing observations from an observed absence', () => {
    expect(observationLabel({ ...OBSERVED_ACCESS, observed_at: null })).toBe(
      'accessObservationUnknown',
    );
    expect(observationLabel({ ...OBSERVED_ACCESS, observed: false })).toBe('accessAbsent');
  });
  it('never treats a snapshot as completion of an unacknowledged operation', () => {
    const entry = { ...OBSERVED_ACCESS, grant: { ...MANAGED_GRANT, write_in_flight: true } };
    expect(observationLabel(entry)).toBe('accessUnverified');
  });
});

describe('access filters and expiry instants', () => {
  it('normalizes encoded URL filters and drops malformed input', () => {
    expect(
      accessSearch({ filters: '{"status":{"values":["present","absent","present"]}}' }).filters,
    ).toBe('{"status":{"values":["absent","present"]}}');
    expect(accessSearch({ filters: '{' }).filters).toBeUndefined();
    expect(
      accessSearch({ filters: '{"management":{"values":["managed"]},"access":{"text":"git"}}' })
        .filters,
    ).toBe('{"access":{"text":"git"}}');
  });
  it('validates route state, bounds search and resets invalid pagination', () => {
    expect(accessSearch({ view: 'invalid', source: 'private', page: -1, q: ' a ' })).toEqual({
      view: undefined,
      source: undefined,
      page: undefined,
      q: 'a',
    });
    expect(accessSearch({ view: 'observed', q: 'x'.repeat(250) }).q).toHaveLength(200);
  });
});
