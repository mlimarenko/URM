import { describe, expect, it } from 'vitest';
import {
  grantNoticePolicyErrors,
  newNoticeStage,
  noticeDraft,
  noticePolicy,
  type GrantNoticeStageDraft,
} from './process-access-settings-model';

const SOURCE = '00000000-0000-4000-8000-000000000001';
function stage(id: string, amount = 7): GrantNoticeStageDraft {
  return {
    ...newNoticeStage(),
    id,
    amount,
    sourceId: SOURCE,
    subject: 'Warning',
    body: 'Hello {person_display_name}',
  };
}
describe('process access settings validation', () => {
  it('has no implicit mail or organisation choices', () => {
    expect(grantNoticePolicyErrors({ stages: [] })).toEqual({});
    expect(noticePolicy({ stages: [] })).toEqual({ stages: [] });
    expect(newNoticeStage()).toMatchObject({ sourceId: '', subject: '', body: '', addresses: '' });
    expect(Number.isNaN(newNoticeStage().amount)).toBe(true);
  });
  it('supports three independently configurable stages and lists', () => {
    const first = stage('first', 7);
    const second = {
      ...stage('second', 2),
      recipient: 'addresses' as const,
      addresses: 'a@example.test\nb@example.test',
      body: 'Second warning',
    };
    const third = { ...stage('third', 12), unit: 'hours' as const, recipient: 'manager' as const };
    const draft = { stages: [first, second, third] };
    expect(grantNoticePolicyErrors(draft)).toEqual({});
    expect(noticePolicy(draft).stages).toMatchObject([
      { timing: { kind: 'before_expiry', offset_seconds: 604800 }, recipients: { kind: 'holder' } },
      {
        timing: { offset_seconds: 172800 },
        recipients: { kind: 'addresses', addresses: ['a@example.test', 'b@example.test'] },
        body: 'Second warning',
      },
      { timing: { offset_seconds: 43200 }, recipients: { kind: 'manager' } },
    ]);
    expect(noticePolicy(noticeDraft(noticePolicy(draft)))).toEqual(noticePolicy(draft));
  });
  it('preserves seconds that do not divide into minutes on renewal', () => {
    const draft = { stages: [{ ...stage('seconds', 149), unit: 'seconds' as const }] };
    expect(noticePolicy(noticeDraft(noticePolicy(draft)))).toEqual(noticePolicy(draft));
  });
  it.each([-1, Number.NaN, 3651, 0.000001])('rejects unrepresentable offset %s', (amount) => {
    const errors = grantNoticePolicyErrors({ stages: [stage('bad', amount)] });
    expect(errors.stages?.bad?.timing).toBe('grantNoticeDurationInvalid');
  });
  it('accepts zero as an empty pre-expiry interval, not an expiry letter', () => {
    const draft = { stages: [stage('zero', 0)] };
    expect(grantNoticePolicyErrors(draft)).toEqual({});
    expect(noticePolicy(draft).stages[0]?.timing).toEqual({
      kind: 'before_expiry',
      offset_seconds: 0,
    });
  });
  it('requires one selected valid source per stage', () => {
    const draft = {
      stages: [
        { ...stage('one'), sourceId: '' },
        { ...stage('two'), sourceId: 'not-a-uuid' },
      ],
    };
    expect(grantNoticePolicyErrors(draft).stages).toEqual({
      one: { source: 'notificationSmtpSourceRequired' },
      two: { source: 'notificationSmtpSourceRequired' },
    });
  });
  it('rejects duplicate recipients instead of silently dropping them', () => {
    const row = {
      ...stage('list'),
      recipient: 'addresses' as const,
      addresses: 'A@example.test\na@example.test',
    };
    expect(grantNoticePolicyErrors({ stages: [row] }).stages?.list?.recipients).toBe(
      'notificationSmtpRecipientsInvalid',
    );
    expect(noticePolicy({ stages: [row] }).stages[0]?.recipients).toEqual({
      kind: 'addresses',
      addresses: ['A@example.test', 'a@example.test'],
    });
  });
  it.each(['', 'bad', 'a@example.test,b@example.test', 'x@example.test\nBcc:other@example.test'])(
    'rejects invalid list %j',
    (addresses) => {
      expect(
        grantNoticePolicyErrors({
          stages: [{ ...stage('list'), recipient: 'addresses', addresses }],
        }).stages?.list?.recipients,
      ).toBeTruthy();
    },
  );
  it('bounds stage and recipient counts', () => {
    expect(
      grantNoticePolicyErrors({ stages: Array.from({ length: 21 }, (_, n) => stage(String(n))) })
        .policy,
    ).toBe('grantNoticeStageLimit');
    const addresses = Array.from({ length: 101 }, (_, n) => `person${String(n)}@example.test`).join(
      '\n',
    );
    expect(
      grantNoticePolicyErrors({ stages: [{ ...stage('list'), recipient: 'addresses', addresses }] })
        .stages?.list?.recipients,
    ).toBe('notificationSmtpRecipientsLimit');
  });
  it('rejects duplicate identities and reversed chronology', () => {
    expect(grantNoticePolicyErrors({ stages: [stage('same'), stage('same')] }).policy).toBe(
      'grantNoticeStageLimit',
    );
    expect(grantNoticePolicyErrors({ stages: [stage('late', 1), stage('early', 7)] }).policy).toBe(
      'grantNoticeOrderInvalid',
    );
    expect(
      grantNoticePolicyErrors({
        stages: [{ ...stage('expired'), timing: 'expired' }, stage('before')],
      }).policy,
    ).toBe('grantNoticeOrderInvalid');
  });
  it('never executes expressions or accepts header injection', () => {
    expect(
      grantNoticePolicyErrors({
        stages: [{ ...stage('header'), subject: 'Warning\r\nBcc: other@example.test' }],
      }).stages?.header?.subject,
    ).toBe('notificationInvalidSubject');
    expect(
      grantNoticePolicyErrors({ stages: [{ ...stage('expr'), body: '{{ secret }}' }] }).stages?.expr
        ?.body,
    ).toBe('notificationExpressionsUnsupported');
    expect(
      grantNoticePolicyErrors({ stages: [{ ...stage('token'), body: '{password}' }] }).stages?.token
        ?.body,
    ).toBe('grantNoticePlaceholderInvalid');
  });
  it('bounds Unicode text by characters and requires a subject', () => {
    const draft = { stages: [{ ...stage('body'), subject: '', body: 'a'.repeat(4001) }] };
    expect(grantNoticePolicyErrors(draft).stages?.body).toEqual({
      subject: 'notificationInvalidSubject',
      body: 'notificationInvalidBody',
    });
    expect(
      grantNoticePolicyErrors({ stages: [{ ...stage('unicode'), subject: '👩'.repeat(160) }] }),
    ).toEqual({});
  });
});
