import { describe, expect, it } from 'vitest';
import { auditTarget } from './audit-target';

const subject = '8ac37e05-eec8-4e1a-a9ee-7abbe4517485';
const actor = { subject, display_name: 'e2e-admin' };

describe('audit target label', () => {
  it('distinguishes permissions for accounts and groups without leaking registry IDs', () => {
    const action = 'resource.grant.set';
    const prefix = `${subject}:${subject}:`;
    expect(
      auditTarget({ action, actor, target: `${prefix}user:access.renew:collection:target:` }).label,
    ).toBe('Учётная запись · Продление доступа');
    expect(
      auditTarget({ action, actor, target: `${prefix}group:revoke:object:target:` }).label,
    ).toBe('Группа каталога · Отзыв доступа');
  });
  it('identifies URM as the sign-in target without repeating the actor', () => {
    expect(auditTarget({ action: 'auth.login', target: subject, actor })).toEqual({
      kind: 'text',
      label: 'URM',
    });
  });

  it('explains sign-in decisions without exposing internal evidence', () => {
    const action = 'auth.evidence';
    expect(
      auditTarget({
        action,
        actor,
        target: `${subject}:revision=12:group_count=21:outcome=granted`,
      }).label,
    ).toBe('Вход разрешён · Групп: 21');
    expect(
      auditTarget({ action, actor, target: `${subject}:revision=1:outcome=denied` }, 'en').label,
    ).toBe('Sign-in denied');
  });
  it('does not link request or wait identifiers as employees or runs', () => {
    expect(
      auditTarget({
        action: 'person.create.requested',
        actor,
        target: subject,
        target_label: 'Alex',
      }),
    ).toEqual({ kind: 'text', label: 'Alex' });
    expect(auditTarget({ action: 'run.form.submit', actor, target: subject }).kind).toBe('text');
  });
  it('links people and runs and never shows a bare UUID as the label', () => {
    const id = 'e54a4c6e-0212-469e-a339-776a37335445';
    expect(auditTarget({ action: 'person.retire', target: id, actor })).toMatchObject({
      kind: 'person',
      id,
      label: 'Пользователь',
    });
    expect(
      auditTarget({ action: 'run.cancel_requested', target: id, actor, run_id: id }),
    ).toMatchObject({
      kind: 'run',
      id,
    });
    expect(auditTarget({ action: 'access.grant.revoke', target: id, actor: null }).label).toBe(
      'Доступ',
    );
  });

  it('links a process by name and keeps plain names as they are', () => {
    expect(auditTarget({ action: 'template.publish', target: 'onboarding', actor })).toMatchObject({
      kind: 'process',
      name: 'onboarding',
    });
    expect(
      auditTarget({
        action: 'template.schedule.create',
        target: 'e2e-template-run/94c4a0ee-c0d8-4e1a-a9ee-7abbe4517485',
        actor,
      }),
    ).toMatchObject({
      kind: 'process',
      name: 'e2e-template-run',
      label: 'e2e-template-run',
    });
    expect(auditTarget({ action: 'source.create', target: 'piping-ldap', actor }).label).toBe(
      'piping-ldap',
    );
  });
});
