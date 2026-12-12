import { describe, expect, it } from 'vitest';
import { auditTarget } from './audit-target';

const subject = '8ac37e05-eec8-4e1a-a9ee-7abbe4517485';
const actor = { subject, display_name: 'e2e-admin' };

describe('audit target label', () => {
  it('names the actor when the event targets their own account', () => {
    expect(auditTarget({ action: 'auth.login', target: subject, actor })).toEqual({
      kind: 'actor',
      label: 'e2e-admin',
      full: subject,
    });
  });

  it('links people and runs and never shows a bare UUID as the label', () => {
    const id = 'e54a4c6e-0212-469e-a339-776a37335445';
    expect(auditTarget({ action: 'person.retire', target: id, actor })).toMatchObject({
      kind: 'person',
      id,
      label: 'e54a4c6e…',
    });
    expect(auditTarget({ action: 'run.cancel_requested', target: id, actor })).toMatchObject({
      kind: 'run',
      id,
    });
    expect(auditTarget({ action: 'access.grant.revoke', target: id, actor: null }).label).toBe(
      'e54a4c6e…',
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
      label: 'e2e-template-run · 94c4a0ee…',
    });
    expect(auditTarget({ action: 'source.create', target: 'piping-ldap', actor }).label).toBe(
      'piping-ldap',
    );
  });
});
