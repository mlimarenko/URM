import type { Language } from '@/i18n/context';

export type ServiceId =
  | 'github'
  | 'google-workspace'
  | 'miro'
  | 'yandex-cloud'
  | 'keycloak'
  | 'ldap'
  | 'stalwart'
  | 'smtp';

export interface ServicePresentation {
  readonly icon: ServiceId;
  readonly title: Readonly<Record<Language, string>>;
  readonly description: Readonly<Record<Language, string>>;
}

interface ServiceDefinition extends ServicePresentation {
  readonly aliases: readonly string[];
}

const SERVICES: Record<ServiceId, ServiceDefinition> = {
  github: {
    icon: 'github',
    title: { ru: 'GitHub', en: 'GitHub' },
    description: {
      ru: 'Участники и доступы GitHub.',
      en: 'Members and access in GitHub.',
    },
    aliases: ['github', 'access.github', 'access-github', 'urm-access-github', 'urm_access_github'],
  },
  'google-workspace': {
    icon: 'google-workspace',
    title: { ru: 'Google Workspace', en: 'Google Workspace' },
    description: {
      ru: 'Группы и участники Workspace.',
      en: 'Groups and members in Workspace.',
    },
    aliases: [
      'google_workspace',
      'google-workspace',
      'access.google_workspace',
      'access-google-workspace',
      'urm-access-google-workspace',
      'urm_access_google_workspace',
    ],
  },
  miro: {
    icon: 'miro',
    title: { ru: 'Miro', en: 'Miro' },
    description: {
      ru: 'Команды и участники Miro.',
      en: 'Teams and members in Miro.',
    },
    aliases: ['miro', 'access.miro', 'access-miro', 'urm-access-miro', 'urm_access_miro'],
  },
  'yandex-cloud': {
    icon: 'yandex-cloud',
    title: { ru: 'Yandex Cloud', en: 'Yandex Cloud' },
    description: {
      ru: 'Роли и доступы в Yandex Cloud.',
      en: 'Roles and access in Yandex Cloud.',
    },
    aliases: [
      'yandex_cloud',
      'yandex-cloud',
      'access.yandex_cloud',
      'access-yandex-cloud',
      'urm-access-yandex-cloud',
      'urm_access_yandex_cloud',
    ],
  },
  keycloak: {
    icon: 'keycloak',
    title: { ru: 'Keycloak', en: 'Keycloak' },
    description: {
      ru: 'Пользователи и группы Keycloak.',
      en: 'Users and groups in Keycloak.',
    },
    aliases: ['keycloak', 'idp.keycloak', 'idp-keycloak', 'urm-idp-keycloak', 'urm_idp_keycloak'],
  },
  ldap: {
    icon: 'ldap',
    title: { ru: 'LDAP / Active Directory', en: 'LDAP / Active Directory' },
    description: {
      ru: 'Люди и группы из LDAP или AD.',
      en: 'People and groups from LDAP or AD.',
    },
    aliases: [
      'ldap',
      'directory.ldap',
      'directory-ldap',
      'urm-directory-ldap',
      'urm_directory_ldap',
    ],
  },
  stalwart: {
    icon: 'stalwart',
    title: { ru: 'Stalwart', en: 'Stalwart' },
    description: {
      ru: 'Ящики и учётные записи.',
      en: 'Mailboxes and accounts.',
    },
    aliases: [
      'stalwart',
      'mail.stalwart',
      'mail-stalwart',
      'urm-mail-stalwart',
      'urm_mail_stalwart',
    ],
  },
  smtp: {
    icon: 'smtp',
    title: { ru: 'SMTP', en: 'SMTP' },
    description: {
      ru: 'Отправка писем и напоминаний.',
      en: 'Sending emails and reminders.',
    },
    aliases: ['smtp', 'notify.smtp', 'notify-smtp', 'urm-notify-smtp', 'urm_notify_smtp'],
  },
};

const SERVICE_IDS = new Map<string, ServiceId>();
for (const [id, definition] of Object.entries(SERVICES) as [ServiceId, ServiceDefinition][]) {
  for (const identifier of [id, ...definition.aliases]) {
    SERVICE_IDS.set(identifier, id);
  }
}

/** Resolves provider kinds and installed plugin package names to one presentation record. */
export function serviceIdFor(identifier: string): ServiceId | null {
  return SERVICE_IDS.get(identifier) ?? null;
}

export function servicePresentation(identifier: string): ServicePresentation | null {
  const id = serviceIdFor(identifier);
  return id ? SERVICES[id] : null;
}
