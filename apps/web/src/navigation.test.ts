import { describe, expect, it } from 'vitest';
import { canOpenSection, navigation, navigationGroups } from './navigation';

describe('approved product navigation', () => {
  it('includes the personal inbox among the approved sections', () => {
    expect(navigation.map((item) => item.label.ru)).toEqual([
      'Обзор',
      'Люди',
      'Уведомления',
      'Процессы',
      'Запуски',
      'Отчёты',
      'Журнал',
      'Источники',
      'Секреты',
      'Настройки',
    ]);
    expect(navigation.map((item) => (item.group ? navigationGroups[item.group].ru : null))).toEqual(
      [
        null,
        'Работа',
        'Работа',
        'Автоматизация',
        'Автоматизация',
        'Контроль',
        'Контроль',
        'Администрирование',
        'Администрирование',
        'Администрирование',
      ],
    );
    expect(navigation.map((item) => item.label.en)).toEqual([
      'Overview',
      'People',
      'Notifications',
      'Processes',
      'Runs',
      'Reports',
      'Audit log',
      'Sources',
      'Secrets',
      'Settings',
    ]);
  });
  it('contains neither removed section nor URL alias', () => {
    expect(
      navigation.some((item) =>
        ['/access', '/mail', '/mailboxes', '/reconciliation'].includes(item.to),
      ),
    ).toBe(false);
  });

  it('keeps reports discoverable for each report permission without granting access to other tasks', () => {
    const reports = navigation.find((item) => item.to === '/reports');
    if (!reports) throw new Error('Reports section missing');
    expect(canOpenSection(reports, (permission) => permission === 'access.read')).toBe(true);
    expect(canOpenSection(reports, (permission) => permission === 'audit.read')).toBe(true);
    expect(canOpenSection(reports, () => false)).toBe(false);
  });

  it('gates settings behind settings.manage', () => {
    const settings = navigation.find((item) => item.to === '/settings');
    if (!settings) throw new Error('Settings section missing');
    expect(canOpenSection(settings, () => false)).toBe(false);
    expect(canOpenSection(settings, (permission) => permission === 'settings.manage')).toBe(true);
  });
});
