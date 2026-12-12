import type { Permission } from '@/api';
import { useLanguage, type Language } from '@/i18n/context';

export const navigationGroups = {
  core: { ru: 'Работа', en: 'Work' },
  automation: { ru: 'Автоматизация', en: 'Automation' },
  audit: { ru: 'Контроль', en: 'Oversight' },
  infrastructure: { ru: 'Администрирование', en: 'Administration' },
} as const;

export const navigation = [
  { to: '/', label: { ru: 'Обзор', en: 'Overview' }, group: null, permissions: [] },
  {
    to: '/people',
    label: { ru: 'Люди', en: 'People' },
    group: 'core',
    permissions: ['people.read'],
  },
  {
    to: '/notifications',
    label: { ru: 'Уведомления', en: 'Notifications' },
    group: 'core',
    permissions: ['notifications.read'],
  },
  {
    to: '/processes',
    label: { ru: 'Процессы', en: 'Processes' },
    group: 'automation',
    permissions: ['templates.publish'],
  },
  {
    to: '/runs',
    label: { ru: 'Запуски', en: 'Runs' },
    group: 'automation',
    permissions: ['runs.read'],
  },
  {
    to: '/reports',
    label: { ru: 'Отчёты', en: 'Reports' },
    group: 'audit',
    permissions: ['audit.read', 'access.read'],
  },
  {
    to: '/audit',
    label: { ru: 'Журнал', en: 'Audit log' },
    group: 'audit',
    permissions: ['audit.read'],
  },
  {
    to: '/sources',
    label: { ru: 'Источники', en: 'Sources' },
    group: 'infrastructure',
    permissions: ['sources.manage'],
  },
  {
    to: '/secrets',
    label: { ru: 'Секреты', en: 'Secrets' },
    group: 'infrastructure',
    permissions: ['secrets.manage'],
  },
  {
    to: '/settings',
    label: { ru: 'Настройки', en: 'Settings' },
    group: 'infrastructure',
    // Personal preferences are open to every authenticated principal; the
    // administrative tabs inside are gated separately.
    permissions: [],
  },
] as const satisfies readonly {
  to: string;
  label: Record<Language, string>;
  group: keyof typeof navigationGroups | null;
  permissions: readonly Permission[];
}[];

/** A section may contain separately authorized tasks; its APIs remain independently gated. */
export function canOpenSection(
  section: { permissions: readonly Permission[] },
  can: (permission: Permission) => boolean,
): boolean {
  return section.permissions.length === 0 || section.permissions.some(can);
}

export type SectionPath = (typeof navigation)[number]['to'];

export function useSectionTitle(path: SectionPath): string {
  const { language } = useLanguage();
  const section = navigation.find((item) => item.to === path);
  if (!section) throw new Error(`Unknown section: ${path}`);
  return section.label[language];
}
