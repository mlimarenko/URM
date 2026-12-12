// URM-STUB(dev): каталог процессов по умолчанию из ТЗ, в виде графов.
import type { LaunchForm, ProcessBody } from '@/api/types';
import onboardingBody from '../../../../templates/onboarding.json';
import revokeBody from '../../../../templates/access-revoke.json';
import grantBody from '../../../../templates/access-grant.json';
import adoptBody from '../../../../templates/access-adopt.json';
import renewBody from '../../../../templates/access-renew.json';
import removeObservedBody from '../../../../templates/access-remove-observed.json';
import profileAtomicBody from '../../../../templates/directory-profile-atomic.json';
import profileObservedBody from '../../../../templates/directory-profile-observed.json';
import renameBody from '../../../../templates/directory-rename.json';

interface CatalogTemplate {
  name: string;
  draft?: boolean;
  body: ProcessBody;
}

function inlineForm(properties: Record<string, unknown>): LaunchForm {
  return {
    kind: 'inline',
    schema: {
      type: 'object',
      title: 'Форма запуска',
      properties,
      required: Object.keys(properties),
      additionalProperties: false,
    },
  };
}

const managerMailField = { type: 'string', format: 'email', title: 'Email руководителя' };

const onboarding = onboardingBody as ProcessBody;

const passwordReset: ProcessBody = {
  schema_version: 1,
  launch_form: inlineForm({
    address: { type: 'string', format: 'email', title: 'Адрес ящика' },
    manager_mail: managerMailField,
    password: { type: 'string', format: 'password', writeOnly: true, title: 'Пароль' },
  }),
  start: 'set-password',
  nodes: [
    {
      id: 'set-password',
      name: 'Сменить пароль почтового ящика',
      type: 'action',
      action: 'mail.set_password',
      inputs: {
        source: 'mail-main',
        address: '{{ form.address }}',
        password: 'secret://onboarding-default-password',
      },
      on_fail: 'fail',
    },
    {
      id: 'send-password',
      name: 'Сообщить руководителю о смене пароля',
      type: 'action',
      action: 'notify.send_message',
      inputs: {
        source: 'smtp-notify',
        to: '{{ form.manager_mail }}',
        subject: 'Новый пароль ящика {{ form.address }}',
        body: 'Пароль изменён {{ run.now | date }}',
      },
      on_fail: 'continue',
    },
  ],
  edges: [
    { from: 'set-password', to: 'send-password' },
    { from: 'send-password', to: null },
  ],
};

const accessRevoke = revokeBody as ProcessBody;

const contractorAccess: ProcessBody = {
  schema_version: 1,
  launch_form: inlineForm({
    manager_mail: managerMailField,
    person_id: { type: 'string', title: 'Человек (ID реестра)', format: 'urm-person-id' },
    account_id: { type: 'string', title: 'Учётная запись (ID реестра)', format: 'urm-account-id' },
    group_id: { type: 'string', title: 'Группа (ID реестра)', format: 'urm-group-id' },
    expires_at: { type: 'string', title: 'Доступ до (RFC3339)' },
  }),
  start: 'approve',
  nodes: [
    {
      id: 'approve',
      type: 'approval',
      assignees: '{{ form.manager_mail }}',
      timeout: '48h',
    },
    {
      id: 'grant-window',
      type: 'set',
      values: { expires_at: '{{ form.expires_at }}' },
    },
    {
      id: 'grant',
      name: 'Выдать согласованное назначение подрядчику',
      type: 'action',
      action: 'access.grant',
      inputs: {
        person_id: '{{ form.person_id }}',
        account_id: '{{ form.account_id }}',
        group_id: '{{ form.group_id }}',
        expires_at: '{{ vars.expires_at }}',
        notice_policy: { stages: [] },
      },
      on_fail: 'fail',
    },
    {
      id: 'remember-grant',
      type: 'set',
      values: { grant_id: '{{ steps.grant.output.grant.id }}' },
    },
    { id: 'hold', type: 'wait', until: '{{ vars.expires_at }}' },
    {
      id: 'revoke',
      name: 'Отозвать завершённое назначение подрядчика',
      type: 'action',
      action: 'access.revoke',
      inputs: {
        person_id: '{{ form.person_id }}',
        scope: 'grant',
        grant_id: '{{ vars.grant_id }}',
      },
      on_fail: 'fail',
    },
  ],
  edges: [
    { from: 'approve', to: 'grant-window' },
    { from: 'grant-window', to: 'grant' },
    { from: 'grant', to: 'remember-grant' },
    { from: 'remember-grant', to: 'hold' },
    { from: 'hold', to: 'revoke' },
    { from: 'revoke', to: null },
  ],
};

export const CATALOG_TEMPLATES: CatalogTemplate[] = [
  { name: 'onboarding', body: onboarding },
  { name: 'password-reset', body: passwordReset },
  { name: 'access-revoke', body: accessRevoke },
  { name: 'access-grant', body: grantBody as ProcessBody, draft: true },
  { name: 'access-adopt', body: adoptBody as ProcessBody, draft: true },
  { name: 'access-renew', body: renewBody as ProcessBody, draft: true },
  { name: 'access-remove-observed', body: removeObservedBody as ProcessBody, draft: true },
  { name: 'directory-profile-atomic', body: profileAtomicBody as ProcessBody, draft: true },
  { name: 'directory-profile-observed', body: profileObservedBody as ProcessBody, draft: true },
  { name: 'directory-rename', body: renameBody as ProcessBody, draft: true },
  { name: 'contractor-access', body: contractorAccess, draft: true },
];
