import type { Language } from '@/i18n/context';
import { documentLanguage } from '@/i18n/messages';

const locales: Record<Language, string> = { ru: 'ru-RU', en: 'en-GB' };
const dateTime = Object.fromEntries(
  (['ru', 'en'] as const).map((language) => [
    language,
    new Intl.DateTimeFormat(locales[language], {
      day: '2-digit',
      month: '2-digit',
      year: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    }),
  ]),
) as Record<Language, Intl.DateTimeFormat>;
const dateOnly = Object.fromEntries(
  (['ru', 'en'] as const).map((language) => [
    language,
    new Intl.DateTimeFormat(locales[language], {
      day: '2-digit',
      month: '2-digit',
      year: 'numeric',
    }),
  ]),
) as Record<Language, Intl.DateTimeFormat>;
const numbers = { ru: new Intl.NumberFormat('ru-RU'), en: new Intl.NumberFormat('en-GB') };

/** Тот же источник языка, что у провайдера и meta маршрутов. */
function language(): Language {
  return documentLanguage();
}

type Forms = Readonly<{ one: string; few: string; many: string; other: string }>;

const ruRules = new Intl.PluralRules('ru-RU');
const enRules = new Intl.PluralRules('en-GB');

const units = {
  day: {
    ru: { one: 'день', few: 'дня', many: 'дней', other: 'дня' },
    en: { one: 'day', few: 'days', many: 'days', other: 'days' },
  },
  hour: {
    ru: { one: 'час', few: 'часа', many: 'часов', other: 'часа' },
    en: { one: 'hour', few: 'hours', many: 'hours', other: 'hours' },
  },
  minute: {
    ru: { one: 'минуту', few: 'минуты', many: 'минут', other: 'минуты' },
    en: { one: 'minute', few: 'minutes', many: 'minutes', other: 'minutes' },
  },
  second: {
    ru: { one: 'секунду', few: 'секунды', many: 'секунд', other: 'секунды' },
    en: { one: 'second', few: 'seconds', many: 'seconds', other: 'seconds' },
  },
} satisfies Record<string, Record<Language, Forms>>;

type Unit = keyof typeof units;

function unitWord(count: number, unit: Unit, lang: Language): string {
  const rules = lang === 'en' ? enRules : ruRules;
  const category = rules.select(count);
  const forms: Forms = units[unit][lang];
  return category in forms ? forms[category as keyof Forms] : forms.other;
}

/** «1 день», «2 дня», «5 дней» / «1 day», «2 days»; неизвестное — «—». */
export function formatDays(count: number | null | undefined): string {
  if (count === null || count === undefined) return '—';
  const lang = language();
  return `${formatNumber(count)} ${unitWord(count, 'day', lang)}`;
}

export function formatDateTime(value: string | null | undefined, locale?: Language): string {
  if (!value) return '—';
  return dateTime[locale ?? language()].format(new Date(value));
}

export function formatDate(value: string | null | undefined): string {
  if (!value) return '—';
  return dateOnly[language()].format(new Date(value));
}

export function formatNumber(value: number | null | undefined): string {
  if (value === null || value === undefined) return '—';
  return numbers[language()].format(value);
}

/** «через 12 дней» / «14 days ago» */
export function formatRelativeDays(value: string | null | undefined): string {
  if (!value) return '—';
  const diffMs = new Date(value).getTime() - Date.now();
  const days = Math.round(diffMs / 86_400_000);
  const span = formatDays(Math.abs(days));
  if (language() === 'en') {
    if (days === 0) return 'today';
    return days > 0 ? `in ${span}` : `${span} ago`;
  }
  if (days === 0) return 'сегодня';
  if (days === 1) return 'завтра';
  if (days === -1) return 'вчера';
  return days > 0 ? `через ${span}` : `${span} назад`;
}

export function formatDuration(from: string, to: string | null): string {
  const en = language() === 'en';
  const end = to ? new Date(to).getTime() : Date.now();
  const seconds = Math.max(0, Math.round((end - new Date(from).getTime()) / 1000));
  if (seconds < 60) return `${formatNumber(seconds)} ${en ? 's' : 'с'}`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60)
    return `${formatNumber(minutes)} ${en ? 'min' : 'мин'} ${formatNumber(seconds % 60)} ${en ? 's' : 'с'}`;
  const hours = Math.floor(minutes / 60);
  return `${formatNumber(hours)} ${en ? 'h' : 'ч'} ${formatNumber(minutes % 60)} ${en ? 'min' : 'мин'}`;
}

/** Одиночный интервал: «каждый день», «каждую минуту». */
const ruEverySingle: Record<Unit, string> = {
  day: 'каждый день',
  hour: 'каждый час',
  minute: 'каждую минуту',
  second: 'каждую секунду',
};

const INTERVAL_UNITS: readonly (readonly [number, Unit])[] = [
  [86400, 'day'],
  [3600, 'hour'],
  [60, 'minute'],
];

/** Крупнейшая единица, в которую интервал делится нацело. */
function intervalParts(seconds: number): [number, Unit] {
  const match = INTERVAL_UNITS.find(([size]) => seconds % size === 0);
  return match ? [seconds / match[0], match[1]] : [seconds, 'second'];
}

/** «каждые 2 дня» / «every 12 hours», «каждый час» / «every hour» */
export function formatInterval(seconds: number): string {
  const lang = language();
  const [count, unit] = intervalParts(seconds);
  if (lang === 'en') {
    return count === 1
      ? `every ${unit}`
      : `every ${formatNumber(count)} ${unitWord(count, unit, lang)}`;
  }
  if (count === 1) return ruEverySingle[unit];
  // Число с формой one согласуется в единственном числе: «каждый 21 день», «каждую 21 минуту».
  const feminine = unit === 'minute' || unit === 'second';
  let every = 'каждые';
  if (ruRules.select(count) === 'one') every = feminine ? 'каждую' : 'каждый';
  return `${every} ${formatNumber(count)} ${unitWord(count, unit, lang)}`;
}
