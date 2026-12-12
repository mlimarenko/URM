import { afterEach, describe, expect, it } from 'vitest';
import { formatDate, formatDays, formatInterval, formatNumber, formatRelativeDays } from './format';

function useLanguage(language: 'ru' | 'en') {
  localStorage.setItem('urm.language', language);
}

afterEach(() => {
  localStorage.clear();
});

it('uses the selected language even before the provider has updated <html lang>', () => {
  document.documentElement.lang = 'ru';
  useLanguage('en');
  expect(formatDate('2030-01-02T12:00:00Z')).toBe('02/01/2030');
  expect(formatNumber(1234)).toBe('1,234');
  expect(formatInterval(3600)).toBe('every hour');
  useLanguage('ru');
  expect(formatDate('2030-01-02T12:00:00Z')).toBe('02.01.2030');
  expect(formatInterval(3600)).toBe('каждый час');
});

describe('day counts decline like the language does', () => {
  it.each([
    [1, '1 день'],
    [2, '2 дня'],
    [5, '5 дней'],
    [11, '11 дней'],
    [21, '21 день'],
    [22, '22 дня'],
    [25, '25 дней'],
    [111, '111 дней'],
  ])('ru %i', (count, expected) => {
    useLanguage('ru');
    expect(formatDays(count)).toBe(expected);
  });
  it('en', () => {
    useLanguage('en');
    expect(formatDays(1)).toBe('1 day');
    expect(formatDays(2)).toBe('2 days');
  });
});

describe('schedule interval wording', () => {
  it('names each unit with correct singular and plural forms', () => {
    useLanguage('en');
    expect(formatInterval(86400)).toBe('every day');
    expect(formatInterval(172800)).toBe('every 2 days');
    expect(formatInterval(3600)).toBe('every hour');
    expect(formatInterval(7200)).toBe('every 2 hours');
    expect(formatInterval(60)).toBe('every minute');
    expect(formatInterval(120)).toBe('every 2 minutes');
    expect(formatInterval(1)).toBe('every second');
    expect(formatInterval(45)).toBe('every 45 seconds');
    useLanguage('ru');
    expect(formatInterval(86400)).toBe('каждый день');
    expect(formatInterval(172800)).toBe('каждые 2 дня');
    expect(formatInterval(432000)).toBe('каждые 5 дней');
    expect(formatInterval(3600)).toBe('каждый час');
    expect(formatInterval(7200)).toBe('каждые 2 часа');
    expect(formatInterval(60)).toBe('каждую минуту');
    expect(formatInterval(300)).toBe('каждые 5 минут');
    expect(formatInterval(45)).toBe('каждые 45 секунд');
  });
});

describe('relative day wording', () => {
  it('separates today, future and past in both languages', () => {
    const now = Date.now();
    const day = 86_400_000;
    useLanguage('en');
    expect(formatRelativeDays(new Date(now).toISOString())).toBe('today');
    expect(formatRelativeDays(new Date(now + 2 * day).toISOString())).toBe('in 2 days');
    expect(formatRelativeDays(new Date(now - day).toISOString())).toBe('1 day ago');
    useLanguage('ru');
    expect(formatRelativeDays(new Date(now).toISOString())).toBe('сегодня');
    expect(formatRelativeDays(new Date(now + day).toISOString())).toBe('завтра');
    expect(formatRelativeDays(new Date(now - day).toISOString())).toBe('вчера');
    expect(formatRelativeDays(new Date(now + 2 * day).toISOString())).toBe('через 2 дня');
    expect(formatRelativeDays(new Date(now + 32 * day).toISOString())).toBe('через 32 дня');
    expect(formatRelativeDays(new Date(now - 5 * day).toISOString())).toBe('5 дней назад');
  });
});
