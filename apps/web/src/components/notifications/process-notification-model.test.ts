import { describe, expect, it } from 'vitest';
import type { ProcessNotificationRule } from '@/api';
import {
  isNotificationEmail,
  normalizeNotificationRule,
  notificationRuleProblem,
} from './process-notification-model';

const rule: ProcessNotificationRule = {
  id: 'done',
  event: 'run.succeeded',
  subject: 'Готово',
  body: 'Данные\nсохранены.',
};

describe('notification rule authoring', () => {
  it('defaults to the initiating principal without requiring an SMTP source', () => {
    expect(notificationRuleProblem(rule)).toBeNull();
    expect(rule).not.toHaveProperty('channels');
  });
  it('keeps literal text and counts Unicode characters rather than UTF16 units', () => {
    expect(notificationRuleProblem({ ...rule, subject: '🙂'.repeat(160) })).toBeNull();
    expect(notificationRuleProblem({ ...rule, subject: '🙂'.repeat(161) })).toBe(
      'notificationInvalidSubject',
    );
    expect(notificationRuleProblem({ ...rule, body: '\tplain text\n' })).toBeNull();
    expect(notificationRuleProblem({ ...rule, body: '{{ secret }}' })).toBe(
      'notificationExpressionsUnsupported',
    );
  });
  it('rejects empty audiences and invalid text without inventing a recipient', () => {
    expect(
      notificationRuleProblem({ ...rule, recipients: { initiator: false, principal_ids: [] } }),
    ).toBe('notificationNoRecipients');
    expect(notificationRuleProblem({ ...rule, subject: '   ' })).toBe('notificationInvalidSubject');
    expect(notificationRuleProblem({ ...rule, body: 'a\u0000b' })).toBe('notificationInvalidBody');
    expect(notificationRuleProblem({ ...rule, body: 'first\r\nsecond' })).toBe(
      'notificationInvalidBody',
    );
    expect(notificationRuleProblem({ ...rule, body: 'first\nsecond' })).toBeNull();
  });
});

const smtpSource = '8c6f2a4e-1b2d-4f3a-9c5e-7d8f0a1b2c3d';

describe('notification delivery channels', () => {
  it.each([
    'почта@example.com',
    'a@-example.com',
    'a@exa_mple.com',
    '.a@example.com',
    'a..b@example.com',
  ])('rejects an address unsupported by the SMTP authoring contract: %s', (address) => {
    expect(isNotificationEmail(address)).toBe(false);
  });
  it('accepts a mixed portal and SMTP rule with an explicit source and addresses', () => {
    expect(
      notificationRuleProblem({
        ...rule,
        channels: ['portal', 'smtp'],
        recipients: { initiator: true, principal_ids: [] },
        smtp: { source_id: smtpSource, recipients: ['ops@example.invalid'] },
      }),
    ).toBeNull();
  });
  it('accepts an SMTP-only rule with an emptied portal audience', () => {
    expect(
      notificationRuleProblem({
        ...rule,
        channels: ['smtp'],
        recipients: { initiator: false, principal_ids: [] },
        smtp: { source_id: smtpSource, recipients: ['ops@example.invalid'] },
      }),
    ).toBeNull();
  });
  it('requires at least one selected channel', () => {
    expect(notificationRuleProblem({ ...rule, channels: [] })).toBe('notificationChannelNone');
  });
  it('requires an existing source and at least one address when SMTP is selected', () => {
    const smtpOnly = {
      ...rule,
      channels: ['smtp' as const],
      recipients: { initiator: false, principal_ids: [] },
    };
    expect(
      notificationRuleProblem({
        ...smtpOnly,
        smtp: { source_id: '', recipients: ['a@b.invalid'] },
      }),
    ).toBe('notificationSmtpSourceRequired');
    expect(
      notificationRuleProblem({
        ...smtpOnly,
        smtp: { source_id: 'not-a-uuid', recipients: ['a@b.invalid'] },
      }),
    ).toBe('notificationSmtpSourceRequired');
    expect(
      notificationRuleProblem({ ...smtpOnly, smtp: { source_id: smtpSource, recipients: [] } }),
    ).toBe('notificationSmtpRecipientsRequired');
  });
  it('rejects lists, header injection, spaces and overlength addresses', () => {
    const withAddresses = (addresses: string[]) =>
      notificationRuleProblem({
        ...rule,
        channels: ['smtp' as const],
        recipients: { initiator: false, principal_ids: [] },
        smtp: { source_id: smtpSource, recipients: addresses },
      });
    expect(withAddresses(['first@example.invalid\nsecond@example.invalid'])).toBe(
      'notificationSmtpRecipientsInvalid',
    );
    expect(withAddresses(['a@example.invalid, b@example.invalid'])).toBe(
      'notificationSmtpRecipientsInvalid',
    );
    expect(withAddresses(['a@example.invalid;b@example.invalid'])).toBe(
      'notificationSmtpRecipientsInvalid',
    );
    expect(withAddresses(['Name <a@example.invalid>'])).toBe('notificationSmtpRecipientsInvalid');
    expect(withAddresses(['a b@example.invalid'])).toBe('notificationSmtpRecipientsInvalid');
    expect(withAddresses([`${'a'.repeat(250)}@example.invalid`])).toBe(
      'notificationSmtpRecipientsInvalid',
    );
    expect(withAddresses(['{{ secret }}@example.invalid'])).toBe(
      'notificationSmtpRecipientsInvalid',
    );
  });
  it('ignores an SMTP configuration while the channel is not selected', () => {
    expect(
      notificationRuleProblem({
        ...rule,
        channels: ['portal'],
        smtp: { source_id: 'not-a-uuid', recipients: ['broken'] },
      }),
    ).toBeNull();
  });
  it('validates a single plain address conservatively', () => {
    expect(isNotificationEmail('ops@example.invalid')).toBe(true);
    expect(isNotificationEmail('first.last+tag@sub.example.invalid')).toBe(true);
    expect(isNotificationEmail(' a@example.invalid ')).toBe(true);
    expect(isNotificationEmail('ops@example')).toBe(false);
    expect(isNotificationEmail('a@b@example.invalid')).toBe(false);
    expect(isNotificationEmail('a@example.invalid\nBcc: x@y.invalid')).toBe(false);
    expect(isNotificationEmail('a@example.invalid, b@example.invalid')).toBe(false);
    expect(isNotificationEmail('a@example.invalid;b@example.invalid')).toBe(false);
    expect(isNotificationEmail('')).toBe(false);
  });
  it('rejects duplicate SMTP addresses case-insensitively', () => {
    expect(
      notificationRuleProblem({
        ...rule,
        channels: ['smtp' as const],
        recipients: { initiator: false, principal_ids: [] },
        smtp: {
          source_id: smtpSource,
          recipients: ['ops@example.invalid', 'OPS@example.invalid'],
        },
      }),
    ).toBe('notificationSmtpRecipientsInvalid');
  });
  it('rejects non-UUID or duplicate portal principals', () => {
    const principal = '6066b744-36d9-4c20-a882-ed18abc92e85';
    expect(
      notificationRuleProblem({
        ...rule,
        channels: ['portal'],
        recipients: { initiator: true, principal_ids: ['not-a-uuid'] },
      }),
    ).toBe('notificationRecipientsInvalid');
    expect(
      notificationRuleProblem({
        ...rule,
        channels: ['portal'],
        recipients: { initiator: true, principal_ids: [principal, principal.toUpperCase()] },
      }),
    ).toBe('notificationRecipientsInvalid');
  });
  it('normalizes the emitted rule: SMTP is omitted when off, the portal audience is emptied when off', () => {
    const portalOff = normalizeNotificationRule({
      ...rule,
      channels: ['smtp'],
      recipients: { initiator: true, principal_ids: ['principal-1'] },
      smtp: {
        source_id: smtpSource,
        recipients: [' ops@example.invalid ', '', 'ops2@example.invalid'],
      },
    });
    expect(portalOff.channels).toEqual(['smtp']);
    expect(portalOff.recipients).toEqual({ initiator: false, principal_ids: [] });
    expect(portalOff.smtp).toEqual({
      source_id: smtpSource,
      recipients: ['ops@example.invalid', 'ops2@example.invalid'],
    });

    const smtpOff = normalizeNotificationRule({
      ...rule,
      channels: ['portal'],
      recipients: { initiator: true, principal_ids: ['principal-1'] },
      smtp: { source_id: smtpSource, recipients: ['ops@example.invalid'] },
    });
    expect(smtpOff.channels).toEqual(['portal']);
    expect(smtpOff.recipients).toEqual({ initiator: true, principal_ids: ['principal-1'] });
    expect(smtpOff).not.toHaveProperty('smtp');
  });
});
