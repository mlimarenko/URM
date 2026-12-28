import { describe, expect, it } from 'vitest';
import {
  capabilityLabel,
  directoryState,
  auditActionLabel,
  auditActionOptions,
  roleLabel,
  sourceTypeLabel,
  sourceTypeHint,
  workflowTypeLabel,
  runStatusLabel,
  stepStatusLabel,
  grantStateLabel,
  personRequestStateLabel,
  nodeTypeLabel,
  onFailLabel,
  graphDiagnosticLabel,
  permissionLabel,
} from './vocabulary';
import type { AccessGrant, AccessGrantReportItem } from '@/api';

const grant = {
  state: 'active',
  apply_state: 'applied',
  revoke_reason: null,
  membership_removed_at: null,
  remove_error: null,
  apply_error: null,
} as AccessGrant;

describe('source connection vocabulary', () => {
  it('names process-cancellation closure separately from manual revocation', () => {
    expect(auditActionLabel('access.grant.cancellation_closed', 'ru')).toBe(
      'Назначение закрыто при отмене процесса',
    );
    expect(auditActionLabel('access.grant.cancellation_closed', 'en')).toBe(
      'Access assignment closed on process cancellation',
    );
    expect(auditActionOptions('ru')).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ value: 'access.grant.cancellation_closed' }),
      ]),
    );
  });
  it('uses the UI language for built-in connections and the schema for a custom module', () => {
    expect(sourceTypeLabel('directory.ldap', 'ru')).toBe('LDAP / Active Directory');
    expect(sourceTypeLabel('notify.smtp', 'en')).toBe('SMTP');
    expect(sourceTypeHint('mail.stalwart', 'ru')).toBe('Ящики и учётные записи.');
    expect(sourceTypeLabel('example.hr', 'ru', 'Кадровый учёт')).toBe('Кадровый учёт');
    expect(sourceTypeHint('example.hr', 'ru', 'Обмен с HR')).toBe('Обмен с HR');
    expect(sourceTypeLabel('example.hr', 'ru')).toBe('example.hr');
  });

  it.each(['constructor', 'toString', '__proto__'])(
    'treats inherited property %s as an unknown wire code',
    (code) => {
      expect(sourceTypeLabel(code, 'ru', 'Собственный модуль')).toBe('Собственный модуль');
      expect(sourceTypeHint(code, 'ru', 'Назначение модуля')).toBe('Назначение модуля');
      for (const label of [
        workflowTypeLabel,
        nodeTypeLabel,
        capabilityLabel,
        onFailLabel,
        roleLabel,
        permissionLabel,
      ]) {
        expect(label(code, 'ru')).toBe(code);
      }
      expect(auditActionLabel(code, 'ru')).toBe('Другое событие');
      expect(runStatusLabel(code, 'ru')).toBe(runStatusLabel('unknown', 'ru'));
      expect(stepStatusLabel(code, 'ru')).toBe(stepStatusLabel('unknown', 'ru'));
      expect(grantStateLabel(code, 'ru')).toBe(grantStateLabel('unknown', 'ru'));
      expect(personRequestStateLabel(code, 'ru')).toBe(personRequestStateLabel('unknown', 'ru'));
      expect(graphDiagnosticLabel(code, 'ru')).toBe(graphDiagnosticLabel('unknown', 'ru'));
    },
  );
});

describe('nullable principal role', () => {
  it('labels absence without inventing a role code', () => {
    expect(roleLabel(null, 'ru')).toBe('Без роли');
    expect(roleLabel(null, 'en')).toBe('No role');
    expect(roleLabel('custom', 'en')).toBe('custom');
    expect(roleLabel('urm-admin', 'en')).toBe('Administrator');
    expect(roleLabel('urm-operator', 'ru')).toBe('Оператор');
    expect(roleLabel('urm-readonly', 'en')).toBe('Read-only');
  });
});

describe('canonical process block vocabulary', () => {
  it('labels late forms without keeping an obsolete end block type', () => {
    expect(nodeTypeLabel('form', 'ru')).toBe('Форма ответа');
    expect(nodeTypeLabel('form', 'en')).toBe('Answer form');
    expect(nodeTypeLabel('end', 'ru')).toBe('end');
  });
  it('explains current terminal and default-branch diagnostic codes', () => {
    for (const language of ['ru', 'en'] as const) {
      for (const code of [
        'edge_missing_target',
        'invalid_edge_to',
        'closed_cycle',
        'missing_default_edge',
        'multiple_default_edges',
      ]) {
        expect(graphDiagnosticLabel(code, language)).not.toBe(
          graphDiagnosticLabel('unknown-code', language),
        );
      }
    }
  });
});

describe('form audit producer vocabulary', () => {
  it('translates every action emitted by the API and exposes it in the filter', () => {
    const actions = ['form.create', 'form.update', 'form.publish'];
    for (const language of ['ru', 'en'] as const) {
      for (const action of actions) {
        expect(auditActionLabel(action, language)).not.toBe(action);
        expect(auditActionOptions(language)).toContainEqual({
          value: action,
          label: auditActionLabel(action, language),
        });
      }
    }
  });
});

describe('local authentication audit producer vocabulary', () => {
  it('translates local account configuration and disable actions in both languages and filters', () => {
    for (const language of ['ru', 'en'] as const) {
      for (const action of [
        'auth.login',
        'auth.local_admin.configure',
        'auth.local_admin.disable',
      ]) {
        const label = auditActionLabel(action, language);
        expect(label).not.toBe(action);
        expect(auditActionOptions(language)).toContainEqual({ value: action, label });
      }
    }
  });
});

describe('account capability names', () => {
  it('translates known provider codes and keeps unknown ones visible as codes', () => {
    expect(capabilityLabel('reset_password', 'ru')).toBe('сбросить пароль');
    expect(capabilityLabel('disable', 'en')).toBe('disable');
    expect(capabilityLabel('disable_user', 'ru')).toBe('отключить');
    expect(capabilityLabel('vendor.rotate_badge', 'ru')).toBe('vendor.rotate_badge');
  });
});

describe('independent directory state', () => {
  it('does not infer directory revocation from recorded URM state', () => {
    expect(directoryState({ ...grant, state: 'revoked' }).label).toBe('добавлено в каталог');
  });
  it('uses the explicit removal outcome regardless of URM state', () => {
    expect(
      directoryState({
        ...grant,
        state: 'expired',
        revoke_reason: 'expired',
        membership_removed_at: '2026-09-27T00:00:00Z',
      }).label,
    ).toBe('удалено из каталога');
  });
  it('unknown apply state is neither success nor pending', () => {
    expect(directoryState({ ...grant, apply_state: 'unrecognized' }).tone).toBe('unknown');
  });
  it('does not label a report without a write-mode field as read-only', () => {
    const report = {
      ...grant,
      account_external_id: 'account',
      login: 'person',
      person_name: 'Person',
      source_name: 'directory',
      group_external_id: 'CN=Finance',
      expires_at: '2026-10-01T00:00:00Z',
      notice_policy: { stages: [] },
    } satisfies AccessGrantReportItem;
    Reflect.deleteProperty(report, 'source_allows_writes');
    expect(directoryState(report).label).not.toMatch(/только чтение/);
  });
});
