// URM-STUB(dev): вымышленный, но правдоподобный по объёму набор данных.
// Живёт в памяти, состояние меняется между запросами (создание, отзыв,
// прогресс запуска). Удаляется вместе с моками при подключении бэкенда.
import { faker } from '@faker-js/faker';
import type {
  AccessGrant,
  ActionDefinition,
  Account,
  AuditEvent,
  DirectoryGroup,
  GroupRoleMapping,
  PersonDetail,
  PersonRequest,
  Principal,
  ProcessBody,
  Provider,
  RoleDefinition,
  RunStepLogItem,
  RunSummary,
  RunStep,
  Schedule,
  Secret,
  Source,
  Template,
  ResourceLaunchContract,
} from '@/api/types';
import { CATALOG_TEMPLATES } from './catalog';
import { translit } from '@/lib/translit';

faker.seed(20260926);
faker.setDefaultRefDate(new Date('2026-09-26T09:00:00Z'));

const now = () => new Date();
const iso = (d: Date) => d.toISOString();
const daysAgo = (n: number) => new Date(Date.now() - n * 86_400_000);
const daysAhead = (n: number) => new Date(Date.now() + n * 86_400_000);
const uuid = () => faker.string.uuid();
/** Мок-источник ссылается на секрет по имени; имя повторяет имя источника. */
const secretRef = (source: string, purpose?: string): string =>
  purpose ? `${source}-${purpose}` : source;

function requireFixture<T>(value: T | undefined | null, description: string): T {
  if (value === undefined || value === null) throw new Error(`Fixture is missing ${description}`);
  return value;
}

const DOMAIN = 'romashka.local';

/* -------------------------------- Источники ------------------------------- */

export interface DbSource extends Source {
  allows_writes: boolean;
  reachable: boolean;
  unreachable_error: string | null;
}

function mkSource(
  name: string,
  kind: string,
  config: Record<string, unknown>,
  opts: {
    allows_writes: boolean;
    can_create_person: boolean;
    requires_person_approval?: boolean;
    reachable?: boolean;
    error?: string;
  },
): DbSource {
  return {
    id: uuid(),
    name,
    kind,
    config,
    can_create_person: opts.can_create_person,
    requires_person_approval: opts.requires_person_approval ?? false,
    sync_requested_at: iso(daysAgo(0.02)),
    created_at: iso(daysAgo(240)),
    updated_at: iso(daysAgo(3)),
    allows_writes: opts.allows_writes,
    reachable: opts.reachable ?? true,
    unreachable_error: opts.error ?? null,
  };
}

export const sources: DbSource[] = [
  mkSource(
    'ad-head',
    'directory.ldap',
    {
      dialect: 'active_directory',
      hosts: ['dc01.romashka.local', 'dc02.romashka.local'],
      port: 636,
      mode: 'ldaps',
      base_dn: 'DC=romashka,DC=local',
      bind_dn: 'CN=svc-urm,OU=Service,DC=romashka,DC=local',
      bind_password_ref: secretRef('ad-head', 'bind'),
      allow_writes: true,
    },
    { allows_writes: true, can_create_person: true },
  ),
  mkSource(
    'ldap-branch',
    'directory.ldap',
    {
      dialect: 'openldap',
      hosts: ['ldap.branch.romashka.local'],
      port: 389,
      mode: 'starttls',
      base_dn: 'dc=branch,dc=romashka,dc=local',
      bind_dn: 'cn=urm,dc=branch,dc=romashka,dc=local',
      bind_password_ref: secretRef('ldap-branch', 'bind'),
      allow_writes: false,
    },
    { allows_writes: false, can_create_person: false },
  ),
  mkSource(
    'ad-legacy',
    'directory.ldap',
    {
      dialect: 'active_directory',
      hosts: ['dc-legacy.romashka.local'],
      port: 636,
      mode: 'ldaps',
      base_dn: 'DC=legacy,DC=romashka,DC=local',
      bind_dn: 'CN=urm,OU=Service,DC=legacy,DC=romashka,DC=local',
      bind_password_ref: secretRef('ad-legacy', 'bind'),
      allow_writes: true,
    },
    {
      allows_writes: true,
      can_create_person: false,
      reachable: false,
      error: 'dial tcp dc-legacy.romashka.local:636: i/o timeout',
    },
  ),
  mkSource(
    'mail-main',
    'mail.stalwart',
    {
      base_url: 'https://mail.romashka.local',
      admin_username: 'urm-admin',
      admin_password_ref: secretRef('mail-main', 'admin'),
    },
    { allows_writes: true, can_create_person: false },
  ),
  mkSource(
    'smtp-notify',
    'notify.smtp',
    {
      hosts: ['smtp.romashka.local'],
      port: 587,
      mode: 'starttls',
      from_address: 'urm@romashka.local',
      username: 'urm',
      password_ref: secretRef('smtp-notify'),
    },
    { allows_writes: true, can_create_person: false },
  ),
];

export const sourceByName = (name: string) => sources.find((s) => s.name === name);
export const sourceById = (id: string) => sources.find((s) => s.id === id);
const directorySources = () => sources.filter((s) => s.kind === 'directory.ldap');
const SMTP_SOURCE_ID = sources.find((s) => s.kind === 'notify.smtp')?.id ?? null;

/** Самое раннее настроенное предупреждение открывает окно «истекает». */
export function noticeLeadDays(grant: AccessGrant): number | null {
  if (!grant.notice_policy) return null;
  const leads = grant.notice_policy.stages.flatMap((stage) =>
    stage.timing.kind === 'before_expiry' ? [stage.timing.offset_seconds / 86_400] : [],
  );
  return leads.length ? Math.max(...leads) : null;
}

/* --------------------------------- Группы --------------------------------- */

const GROUP_NAMES = [
  'Финансы-Чтение',
  'Финансы-Платежи',
  '1С-Пользователи',
  '1С-Администраторы',
  'VPN-Сотрудники',
  'VPN-Подрядчики',
  'Склад-Кладовщики',
  'Склад-Инвентаризация',
  'Логистика-Диспетчеры',
  'Логистика-Отчёты',
  'HR-Кадры',
  'HR-Расчёт',
  'ИТ-Хелпдеск',
  'ИТ-Серверы',
  'Продажи-CRM',
  'Продажи-Скидки',
  'Закупки-Заявки',
  'Закупки-Договоры',
  'Юристы-Архив',
  'Маркетинг-Общий',
  'Безопасность-Просмотр',
  'Безопасность-Аудит',
  'Печать-Цветная',
  'Общий-Файловый-Ресурс',
  'Совещания-Видеосвязь',
  'Проект-Ромашка-2026',
  'Проект-Миграция-Почты',
  'Внешние-Аудиторы',
  'Стажёры',
  'Руководители-Подразделений',
];

function managementUnavailableReason(
  src: ReturnType<typeof directorySources>[number],
): string | null {
  if (src.config.dialect === 'openldap')
    return 'OpenLDAP membership writes require transactional opt-in, encryption and explicit parent DNs';
  return src.allows_writes ? null : 'the source does not allow writes';
}

export const groups: (DirectoryGroup & { external_id: string })[] = [];
for (const src of directorySources()) {
  const count = src.name === 'ad-head' ? GROUP_NAMES.length : 12;
  for (let i = 0; i < count; i++) {
    const display = requireFixture(GROUP_NAMES[i % GROUP_NAMES.length], 'group name');
    const base = src.config.base_dn as string;
    groups.push({
      id: uuid(),
      source_id: src.id,
      source_name: src.name,
      locator_dn:
        src.name === 'ad-head'
          ? `CN=${display},OU=Groups,${base}`
          : `cn=${display.toLowerCase()},ou=groups,${base}`,
      external_id: uuid(),
      display_name: display,
      members_count: faker.number.int({ min: 2, max: 140 }),
      management_available: src.allows_writes && src.config.dialect !== 'openldap',
      management_unavailable_reason: managementUnavailableReason(src),
    });
  }
}
// очень длинное имя группы и DN — для проверки вёрстки
groups.push({
  id: uuid(),
  source_id: requireFixture(sources[0], 'primary source').id,
  source_name: 'ad-head',
  locator_dn:
    'CN=Проект-Консолидация-Отчётности-Филиалов-Северо-Западного-Округа-2026-Этап-2,OU=Projects,OU=Groups,OU=Departments,DC=romashka,DC=local',
  external_id: uuid(),
  display_name: 'Проект-Консолидация-Отчётности-Филиалов-Северо-Западного-Округа-2026-Этап-2',
  members_count: 7,
  management_available: true,
  management_unavailable_reason: null,
});

export const groupById = (id: string) => groups.find((g) => g.id === id);

/* ---------------------------------- Люди ---------------------------------- */

const DEPARTMENTS = [
  'Финансы',
  'Логистика',
  'Склад',
  'ИТ',
  'Продажи',
  'Закупки',
  'Кадры',
  'Юридический отдел',
  'Маркетинг',
  'Безопасность',
];
const TITLES = [
  'специалист',
  'старший специалист',
  'ведущий специалист',
  'руководитель группы',
  'начальник отдела',
  'инженер',
  'аналитик',
  'менеджер',
];

export interface DbPerson {
  id: string;
  display_name: string;
  given_name: string;
  surname: string;
  login: string;
  department: string;
  title: string;
  primary_source_id: string;
  created_at: string;
  retired_at: string | null;
  retired_reason: string | null;
  retired_by: string | null;
  offboarding: PersonDetail['retirement'] extends null
    ? never
    : {
        id: string;
        state: 'pending' | 'running' | 'completed' | 'failed';
        run_id: string | null;
        created_at: string;
      } | null;
  mail: string;
}

const SURNAMES_M = [
  'Иванов',
  'Ковалёв',
  'Павлов',
  'Смирнов',
  'Орлов',
  'Гусев',
  'Зайцев',
  'Ершов',
  'Носов',
  'Лебедев',
  'Кузнецов',
  'Фомин',
  'Беляев',
  'Тарасов',
  'Соколов',
];
const SURNAMES_F = [
  'Иванова',
  'Ковалёва',
  'Павлова',
  'Смирнова',
  'Орлова',
  'Гусева',
  'Зайцева',
  'Ершова',
  'Носова',
  'Лебедева',
  'Кузнецова',
  'Фомина',
  'Беляева',
  'Тарасова',
  'Соколова',
];
const NAMES_M = [
  'Дмитрий',
  'Игорь',
  'Сергей',
  'Алексей',
  'Пётр',
  'Николай',
  'Максим',
  'Андрей',
  'Роман',
  'Павел',
];
const NAMES_F = [
  'Анна',
  'Мария',
  'Елена',
  'Ольга',
  'Ирина',
  'Наталья',
  'Татьяна',
  'Светлана',
  'Дарья',
  'Полина',
];
const PATRO_M = ['Сергеевич', 'Иванович', 'Петрович', 'Алексеевич', 'Николаевич'];
const PATRO_F = ['Сергеевна', 'Ивановна', 'Петровна', 'Алексеевна', 'Николаевна'];

export const people: DbPerson[] = [];
const usedLogins = new Set<string>();

function makeLogin(given: string, surname: string) {
  const initial = requireFixture(translit(given)[0]?.toLowerCase(), 'first login character');
  const base = `${initial}.${translit(surname).toLowerCase()}`;
  let login = base;
  let i = 2;
  while (usedLogins.has(login)) login = `${base}${String(i++)}`;
  usedLogins.add(login);
  return login;
}

const PERSON_COUNT = 418;
for (let i = 0; i < PERSON_COUNT; i++) {
  const female = faker.datatype.boolean();
  const surname = faker.helpers.arrayElement(female ? SURNAMES_F : SURNAMES_M);
  const given = faker.helpers.arrayElement(female ? NAMES_F : NAMES_M);
  const patronymic = faker.helpers.arrayElement(female ? PATRO_F : PATRO_M);
  const login = makeLogin(given, surname);
  const src: DbSource = faker.helpers.weightedArrayElement([
    { weight: 8, value: requireFixture(sources[0], 'primary source') },
    { weight: 2, value: requireFixture(sources[1], 'branch source') },
  ]);
  const retired = faker.number.int({ min: 0, max: 100 }) < 9;
  const retiredAt = retired ? daysAgo(faker.number.int({ min: 1, max: 200 })) : null;
  const offState = retired
    ? faker.helpers.weightedArrayElement([
        { weight: 6, value: 'completed' as const },
        { weight: 2, value: 'failed' as const },
        { weight: 1, value: 'running' as const },
        { weight: 1, value: 'pending' as const },
      ])
    : null;
  people.push({
    id: uuid(),
    display_name: `${surname} ${given} ${patronymic}`,
    given_name: given,
    surname,
    login,
    department: faker.helpers.arrayElement(DEPARTMENTS),
    title: faker.helpers.arrayElement(TITLES),
    primary_source_id: src.id,
    created_at: iso(daysAgo(faker.number.int({ min: 5, max: 1500 }))),
    retired_at: retiredAt ? iso(retiredAt) : null,
    retired_reason: retired
      ? faker.helpers.arrayElement([
          'по собственному желанию',
          'окончание договора',
          'перевод в филиал',
          null,
        ])
      : null,
    retired_by: retired ? 'urm-admin@romashka.local' : null,
    offboarding:
      retired && offState && retiredAt
        ? { id: uuid(), state: offState, run_id: null, created_at: iso(retiredAt) }
        : null,
    mail: `${login}@${DOMAIN}`,
  });
}

// очень длинное имя — проверка вёрстки
people.push({
  id: uuid(),
  display_name: 'Христофорова-Преображенская Александра Константиновна',
  given_name: 'Александра',
  surname: 'Христофорова-Преображенская',
  login: 'a.hristoforova-preobrazhenskaya',
  department: 'Юридический отдел',
  title: 'ведущий специалист',
  primary_source_id: requireFixture(sources[0], 'primary source').id,
  created_at: iso(daysAgo(600)),
  retired_at: null,
  retired_reason: null,
  retired_by: null,
  offboarding: null,
  mail: 'a.hristoforova-preobrazhenskaya@romashka.local',
});

export const personById = (id: string) => people.find((p) => p.id === id);

/* -------------------------------- Учётки ---------------------------------- */

export interface DbAccount extends Account {
  external_id: string;
  login: string;
  person_id: string | null;
  last_login_at: string | null;
  never_logged_in: boolean;
  enabled: boolean;
}

export const accounts: DbAccount[] = [];

function accountCaps(src: DbSource): Record<string, boolean> | null {
  if (src.name === 'ad-legacy') return null; // источник не сообщил возможности
  return {
    create_user: src.allows_writes,
    add_to_groups: src.allows_writes,
    remove_from_groups: src.allows_writes,
    disable_user: src.allows_writes,
    set_password: src.allows_writes,
    move_user: src.allows_writes,
    reset_password: src.allows_writes,
    unlock_user: src.allows_writes,
  };
}

for (const person of people) {
  const primary = requireFixture(sourceById(person.primary_source_id), 'person source');
  const srcList: DbSource[] = [primary];
  if (faker.number.int({ min: 0, max: 10 }) > 7) {
    const extra = sources.find((s) => s.kind === 'directory.ldap' && s.id !== primary.id);
    if (extra) srcList.push(extra);
  }
  for (const src of srcList) {
    const base = src.config.base_dn as string;
    const ou = person.retired_at ? 'OU=Quarantine' : `OU=${person.department}`;
    const neverLogged = faker.number.int({ min: 0, max: 100 }) < 7;
    const lastLogin = neverLogged ? null : daysAgo(faker.number.int({ min: 0, max: 520 }));
    const srcGroups = groups.filter((g) => g.source_id === src.id);
    accounts.push({
      id: uuid(),
      source_id: src.id,
      source_name: src.name,
      locator_dn:
        src.name === 'ldap-branch'
          ? `uid=${person.login},ou=people,${base}`
          : `CN=${person.display_name},${ou},${base}`,
      external_id: uuid(),
      attributes: {
        sAMAccountName: person.login,
        userPrincipalName: `${person.login}@${DOMAIN}`,
        displayName: person.display_name,
        department: person.department,
        title: person.title,
        mail: person.mail,
        userAccountControl: person.retired_at ? 514 : 512,
        whenCreated: person.created_at,
        lastLogonTimestamp: lastLogin ? iso(lastLogin) : null,
      },
      capabilities: accountCaps(src),
      management_available: managementUnavailableReason(src) === null,
      management_unavailable_reason: managementUnavailableReason(src),
      groups: faker.helpers
        .arrayElements(srcGroups, faker.number.int({ min: 0, max: 6 }))
        .map((g) => ({
          id: g.id,
          external_id: g.external_id,
          locator_dn: g.locator_dn,
        })),
      absent_since:
        faker.number.int({ min: 0, max: 100 }) < 3
          ? iso(daysAgo(faker.number.int({ min: 1, max: 40 })))
          : null,
      login: person.login,
      person_id: person.id,
      last_login_at: lastLogin ? iso(lastLogin) : null,
      never_logged_in: neverLogged,
      enabled: !person.retired_at,
    });
  }
}

// c1: учётки без человека
for (let i = 0; i < 14; i++) {
  const src = requireFixture(sources[0], 'primary source');
  const login = `svc-${faker.helpers.slugify(faker.word.noun()).toLowerCase()}${String(i)}`;
  accounts.push({
    id: uuid(),
    source_id: src.id,
    source_name: src.name,
    locator_dn: `CN=${login},OU=Service,DC=romashka,DC=local`,
    external_id: uuid(),
    attributes: { sAMAccountName: login, displayName: login, userAccountControl: 512 },
    capabilities: accountCaps(src),
    management_available: managementUnavailableReason(src) === null,
    management_unavailable_reason: managementUnavailableReason(src),
    groups: [],
    absent_since: null,
    login,
    person_id: null,
    last_login_at: null,
    never_logged_in: true,
    enabled: true,
  });
}

export const accountsOf = (personId: string) => accounts.filter((a) => a.person_id === personId);

/* --------------------------------- Доступы -------------------------------- */

const ADMIN_PRINCIPAL = {
  id: '00000000-0000-4000-8000-000000000001',
  subject: 'urm-admin@romashka.local',
  display_name: 'Администратор URM',
} satisfies Principal;

export const grants: AccessGrant[] = [];

/** One variant of the mock grant history: window, directory state, notices. */
interface GrantVariantSpec {
  /** Days from now until expiry: a fixed number, a draw range, or null for an
   * indefinite grant. A negative day is in the past. */
  expiresInDays: number | [number, number] | null;
  state: AccessGrant['state'];
  applyState: AccessGrant['apply_state'];
  revokedAgoDays?: number | [number, number];
  revokeReason?: AccessGrant['revoke_reason'];
  membershipRemoved?: boolean;
  applyError?: string;
  removeError?: string;
  notify?: number;
}

const GRANT_VARIANTS: readonly GrantVariantSpec[] = [
  // активный, применён
  { expiresInDays: [20, 120], state: 'active', applyState: 'applied' },
  // активный, скоро истекает
  { expiresInDays: [1, 10], state: 'active', applyState: 'applied' },
  // активный, запись не удалась
  {
    expiresInDays: [5, 60],
    state: 'active',
    applyState: 'failed',
    applyError:
      'ldap: add member failed: 0000208D: NameErr: DSID-03100238, problem 2001 (NO_OBJECT)',
  },
  // активный, пишется
  { expiresInDays: [5, 60], state: 'active', applyState: 'pending' },
  // источник только для чтения
  { expiresInDays: [5, 90], state: 'active', applyState: 'recorded' },
  // истёк, ждёт снятия
  { expiresInDays: [-20, -1], state: 'expired', applyState: 'applied' },
  // отозван вручную, членство снято
  {
    expiresInDays: 30,
    state: 'revoked',
    applyState: 'applied',
    revokedAgoDays: [1, 40],
    revokeReason: 'manual',
    membershipRemoved: true,
  },
  // отозван по истечении, снятие не удалось
  {
    expiresInDays: [-30, -2],
    state: 'revoked',
    applyState: 'applied',
    revokedAgoDays: 1,
    revokeReason: 'expired',
    removeError: 'ldap: modify failed: 50 (insufficient access rights)',
  },
  // отозван, нечего снимать (read-only)
  {
    expiresInDays: -5,
    state: 'revoked',
    applyState: 'recorded',
    revokedAgoDays: 4,
    revokeReason: 'expired',
  },
  // истёк просроченный, применён (бывшая ветка default)
  { expiresInDays: [-90, -25], state: 'expired', applyState: 'applied' },
  // бессрочный: живёт до отзыва
  { expiresInDays: null, state: 'active', applyState: 'recorded', notify: 0 },
];

function drawDays(spec: number | [number, number]): number {
  return typeof spec === 'number' ? spec : faker.number.int({ min: spec[0], max: spec[1] });
}

function daysFromNow(days: number): Date {
  return days >= 0 ? daysAhead(days) : daysAgo(-days);
}

/** The window and directory state of one variant, before the source's
 * read-only rule downgrades an applied write to recorded. */
function grantWindow(variant: number): {
  expiresAt: Date | null;
  state: AccessGrant['state'];
  applyState: AccessGrant['apply_state'];
  revokedAt: Date | null;
  revokeReason: AccessGrant['revoke_reason'];
  membershipRemovedAt: Date | null;
  applyError: string | null;
  removeError: string | null;
  notify: number;
} {
  const spec = GRANT_VARIANTS[variant % GRANT_VARIANTS.length];
  if (!spec) {
    throw new Error('the grant variant table must not be empty');
  }
  const revokedAt =
    spec.revokedAgoDays === undefined ? null : daysAgo(drawDays(spec.revokedAgoDays));
  return {
    expiresAt: spec.expiresInDays === null ? null : daysFromNow(drawDays(spec.expiresInDays)),
    state: spec.state,
    applyState: spec.applyState,
    revokedAt,
    revokeReason: spec.revokeReason ?? null,
    membershipRemovedAt: spec.membershipRemoved ? revokedAt : null,
    applyError: spec.applyError ?? null,
    removeError: spec.removeError ?? null,
    notify: spec.notify ?? faker.helpers.arrayElement([3, 7, 14]),
  };
}

function grantNoticePolicy(
  window: ReturnType<typeof grantWindow>,
  variant: number,
): AccessGrant['notice_policy'] {
  if (!SMTP_SOURCE_ID || !window.expiresAt) return { stages: [] };
  const recipients = [
    {
      kind: 'holder' as const,
      lead: window.notify > 0 ? window.notify : null,
      body: 'Your access expires on {expiry}.',
    },
    {
      kind: 'manager' as const,
      lead: variant % 4 === 0 ? 7 : null,
      body: 'Access for {person_display_name} expires on {expiry}.',
    },
  ];
  const stages = recipients.flatMap(({ kind, lead, body }) =>
    lead === null
      ? []
      : [
          {
            id: kind,
            timing: { kind: 'before_expiry' as const, offset_seconds: lead * 86400 },
            source_id: SMTP_SOURCE_ID,
            recipients: { kind },
            subject: 'Access expires soon',
            body,
          },
        ],
  );
  stages.sort((left, right) => right.timing.offset_seconds - left.timing.offset_seconds);
  return { stages };
}

function makeGrant(person: DbPerson, variant: number): AccessGrant | null {
  const personAccounts = accountsOf(person.id);
  if (!personAccounts.length) return null;
  const account = faker.helpers.arrayElement(personAccounts);
  const src = requireFixture(sourceById(account.source_id), 'grant source');
  const srcGroups = groups.filter((g) => g.source_id === src.id);
  if (!srcGroups.length) return null;
  const group = faker.helpers.arrayElement(srcGroups);
  const grantedAt = daysAgo(faker.number.int({ min: 1, max: 180 }));
  const window = grantWindow(variant);
  const expiresAt = window.expiresAt;
  const state = window.state;
  const applyState =
    !src.allows_writes && window.applyState === 'applied' ? 'recorded' : window.applyState;

  return {
    id: uuid(),
    person_id: person.id,
    account_id: account.id,
    account_locator_dn: account.locator_dn,
    group_id: group.id,
    group_external_id: group.external_id,
    group_locator_dn: group.locator_dn,
    source_id: src.id,
    source_name: src.name,
    source_allows_writes: src.allows_writes,
    ownership: applyState === 'applied' ? 'urm' : 'unknown',
    write_in_flight: false,
    granted_at: iso(grantedAt),
    granted_by: ADMIN_PRINCIPAL,
    expires_at: expiresAt ? iso(expiresAt) : null,
    notice_policy: grantNoticePolicy(window, variant),
    state,
    apply_state: applyState,
    applied_at: applyState === 'applied' ? iso(grantedAt) : null,
    apply_error: window.applyError,
    revoked_at: window.revokedAt ? iso(window.revokedAt) : null,
    revoke_reason: window.revokeReason,
    membership_removed_at: window.membershipRemovedAt ? iso(window.membershipRemovedAt) : null,
    remove_error: window.removeError,
  };
}

let variant = 0;
for (const person of faker.helpers.arrayElements(people, 120)) {
  const count = faker.number.int({ min: 1, max: 3 });
  for (let i = 0; i < count; i++) {
    const g = makeGrant(person, variant++);
    if (g) grants.push(g);
  }
}

export const grantsOf = (personId: string) => grants.filter((g) => g.person_id === personId);

/* -------------------------------- Секреты --------------------------------- */

export const secrets: Secret[] = [
  'ad-head-bind',
  'ldap-branch-bind',
  'ad-legacy-bind',
  'mail-main-admin',
  'smtp-notify',
  'onboarding-default-password',
].map((name, i) => ({
  name,
  key_version: i === 0 ? 2 : 1,
  created_at: iso(daysAgo(200 - i * 10)),
}));

/* ------------------------------- Провайдеры ------------------------------- */

export const mockPluginIdentity = {
  content_digest: `sha256:${'a'.repeat(64)}`,
  distribution_version: '0.1.0',
};

export const providers: Provider[] = [
  {
    package: 'urm-directory-ldap',
    ...mockPluginIdentity,
    kind: 'directory.ldap',
    config_schema: {
      type: 'object',
      title: 'Каталог LDAP / Active Directory',
      required: ['hosts', 'port', 'mode', 'base_dn', 'bind_dn', 'bind_password_ref'],
      properties: {
        dialect: {
          type: 'string',
          enum: ['active_directory', 'openldap'],
          default: 'active_directory',
          title: 'Диалект',
        },
        hosts: { type: 'array', items: { type: 'string' }, title: 'Хосты' },
        port: { type: 'integer', default: 636, title: 'Порт' },
        mode: { type: 'string', enum: ['ldaps', 'starttls'], default: 'ldaps', title: 'Транспорт' },
        base_dn: { type: 'string', title: 'Base DN' },
        bind_dn: { type: 'string', title: 'Bind DN' },
        bind_password_ref: { type: 'string', format: 'urm-secret-ref', title: 'Пароль (секрет)' },
        allow_writes: { type: 'boolean', default: false, title: 'Разрешить запись' },
      },
    },
  },
  {
    package: 'urm-mail-stalwart',
    ...mockPluginIdentity,
    kind: 'mail.stalwart',
    config_schema: {
      type: 'object',
      title: 'Почтовый сервер Stalwart',
      required: ['base_url', 'admin_username', 'admin_password_ref'],
      properties: {
        base_url: { type: 'string', title: 'Базовый URL' },
        admin_username: { type: 'string', title: 'Администратор' },
        admin_password_ref: { type: 'string', format: 'urm-secret-ref', title: 'Пароль (секрет)' },
      },
    },
  },
  {
    package: 'urm-notify-smtp',
    ...mockPluginIdentity,
    kind: 'notify.smtp',
    config_schema: {
      type: 'object',
      title: 'Отправка почты SMTP',
      required: ['hosts', 'port', 'mode', 'from_address'],
      properties: {
        hosts: { type: 'array', items: { type: 'string' }, title: 'Хосты' },
        port: { type: 'integer', default: 587, title: 'Порт' },
        mode: {
          type: 'string',
          enum: ['ldaps', 'starttls'],
          default: 'starttls',
          title: 'Транспорт',
        },
        from_address: { type: 'string', title: 'Адрес отправителя' },
        username: { type: 'string', title: 'Пользователь' },
        password_ref: { type: 'string', format: 'urm-secret-ref', title: 'Пароль (секрет)' },
      },
    },
  },
];

/* ---------------------------- Каталог действий ---------------------------- */

interface MockActionDefinition {
  form_check?: boolean;
  name: string;
  provider_kind: string;
  title: string;
  inputs: { name: string; required: boolean; secret: boolean; type: string }[];
}

const mailboxCredentialsInputs = [
  { name: 'source', required: true, secret: false, type: 'string' },
  { name: 'address', required: true, secret: false, type: 'string' },
  { name: 'password', required: true, secret: true, type: 'string' },
];

const providerActions: MockActionDefinition[] = [
  {
    name: 'directory.list_users',
    provider_kind: 'directory.ldap',
    title: 'Список учёток',
    inputs: [{ name: 'source', required: true, secret: false, type: 'string' }],
  },
  {
    name: 'directory.list_groups',
    provider_kind: 'directory.ldap',
    title: 'Список групп',
    inputs: [{ name: 'source', required: true, secret: false, type: 'string' }],
  },
  {
    name: 'directory.create_user',
    provider_kind: 'directory.ldap',
    title: 'Создать учётку',
    inputs: [
      { name: 'config', required: true, secret: false, type: 'object' },
      { name: 'request', required: true, secret: false, type: 'object' },
    ],
  },
  {
    name: 'directory.check_user_create',
    provider_kind: 'directory.ldap',
    title: 'Проверить создание учётки',
    form_check: true,
    inputs: [
      { name: 'source', required: true, secret: false, type: 'string' },
      { name: 'login', required: true, secret: false, type: 'string' },
      { name: 'given_name', required: true, secret: false, type: 'string' },
      { name: 'surname', required: true, secret: false, type: 'string' },
      { name: 'mail', required: true, secret: false, type: 'string' },
    ],
  },
  {
    name: 'directory.update_profile',
    provider_kind: 'directory.ldap',
    title: 'Обновить профиль атомарно',
    inputs: [
      { name: 'config', required: true, secret: false, type: 'object' },
      { name: 'request', required: true, secret: false, type: 'object' },
    ],
  },
  {
    name: 'directory.update_profile_observed',
    provider_kind: 'directory.ldap',
    title: 'Обновить профиль с проверкой наблюдения',
    inputs: [
      { name: 'config', required: true, secret: false, type: 'object' },
      { name: 'request', required: true, secret: false, type: 'object' },
    ],
  },
  {
    name: 'mail.list_mailboxes',
    provider_kind: 'mail.stalwart',
    title: 'Список ящиков',
    inputs: [{ name: 'source', required: true, secret: false, type: 'string' }],
  },
  {
    name: 'mail.get_mailbox',
    provider_kind: 'mail.stalwart',
    title: 'Ящик',
    inputs: [
      { name: 'source', required: true, secret: false, type: 'string' },
      { name: 'address', required: true, secret: false, type: 'string' },
    ],
  },
  {
    name: 'mail.create_mailbox',
    provider_kind: 'mail.stalwart',
    title: 'Создать ящик',
    inputs: [
      ...mailboxCredentialsInputs,
      { name: 'quota_bytes', required: false, secret: false, type: 'integer' },
    ],
  },
  {
    name: 'mail.set_password',
    provider_kind: 'mail.stalwart',
    title: 'Сменить пароль ящика',
    inputs: mailboxCredentialsInputs,
  },
  {
    name: 'mail.set_enabled',
    provider_kind: 'mail.stalwart',
    title: 'Включить/отключить ящик',
    inputs: [
      { name: 'source', required: true, secret: false, type: 'string' },
      { name: 'address', required: true, secret: false, type: 'string' },
      { name: 'enabled', required: true, secret: false, type: 'boolean' },
    ],
  },
  {
    name: 'notify.send_message',
    provider_kind: 'notify.smtp',
    title: 'Отправить письмо',
    inputs: [
      { name: 'source', required: true, secret: false, type: 'string' },
      { name: 'to', required: true, secret: false, type: 'string' },
      { name: 'subject', required: true, secret: false, type: 'string' },
      { name: 'body', required: true, secret: false, type: 'string' },
    ],
  },
];

// Snapshot of the installed urm-access registration schemas. The contract test
// compares these objects with load_manifest() → _manifest_payload(), not a second
// hand-written schema. Identity remains explicitly synthetic in this dev mock.
const noticeDefinitions = {
  Addresses: {
    additionalProperties: false,
    properties: {
      kind: { const: 'addresses', title: 'Kind', type: 'string' },
      addresses: {
        items: { type: 'string' },
        maxItems: 100,
        minItems: 1,
        title: 'Addresses',
        type: 'array',
      },
    },
    required: ['kind', 'addresses'],
    title: 'Addresses',
    type: 'object',
  },
  BeforeExpiry: {
    additionalProperties: false,
    properties: {
      kind: { const: 'before_expiry', title: 'Kind', type: 'string' },
      offset_seconds: { maximum: 315360000, minimum: 0, title: 'Offset Seconds', type: 'integer' },
    },
    required: ['kind', 'offset_seconds'],
    title: 'BeforeExpiry',
    type: 'object',
  },
  Expired: {
    additionalProperties: false,
    properties: { kind: { const: 'expired', title: 'Kind', type: 'string' } },
    required: ['kind'],
    title: 'Expired',
    type: 'object',
  },
  GrantNoticePolicy: {
    additionalProperties: false,
    properties: {
      stages: {
        items: { $ref: '#/$defs/GrantNoticeStage' },
        maxItems: 20,
        title: 'Stages',
        type: 'array',
      },
    },
    required: ['stages'],
    title: 'GrantNoticePolicy',
    type: 'object',
  },
  GrantNoticeStage: {
    additionalProperties: false,
    properties: {
      id: { pattern: '^[A-Za-z0-9_-]{1,64}$', title: 'Id', type: 'string' },
      timing: {
        discriminator: {
          mapping: { before_expiry: '#/$defs/BeforeExpiry', expired: '#/$defs/Expired' },
          propertyName: 'kind',
        },
        oneOf: [{ $ref: '#/$defs/BeforeExpiry' }, { $ref: '#/$defs/Expired' }],
        title: 'Timing',
      },
      source_id: { format: 'uuid', title: 'Source Id', type: 'string' },
      recipients: {
        discriminator: {
          mapping: {
            addresses: '#/$defs/Addresses',
            holder: '#/$defs/Holder',
            manager: '#/$defs/Manager',
          },
          propertyName: 'kind',
        },
        oneOf: [
          { $ref: '#/$defs/Holder' },
          { $ref: '#/$defs/Manager' },
          { $ref: '#/$defs/Addresses' },
        ],
        title: 'Recipients',
      },
      subject: { maxLength: 160, minLength: 1, title: 'Subject', type: 'string' },
      body: { maxLength: 4000, title: 'Body', type: 'string' },
    },
    required: ['id', 'timing', 'source_id', 'recipients', 'subject', 'body'],
    title: 'GrantNoticeStage',
    type: 'object',
  },
  Holder: {
    additionalProperties: false,
    properties: { kind: { const: 'holder', title: 'Kind', type: 'string' } },
    required: ['kind'],
    title: 'Holder',
    type: 'object',
  },
  Manager: {
    additionalProperties: false,
    properties: { kind: { const: 'manager', title: 'Kind', type: 'string' } },
    required: ['kind'],
    title: 'Manager',
    type: 'object',
  },
};
const grantInputs = {
  $defs: noticeDefinitions,
  additionalProperties: false,
  properties: {
    person_id: { format: 'uuid', title: 'Person Id', type: 'string' },
    account_id: { format: 'uuid', title: 'Account Id', type: 'string' },
    group_id: { format: 'uuid', title: 'Group Id', type: 'string' },
    expires_at: { anyOf: [{ type: 'string' }, { type: 'null' }], title: 'Expires At' },
    notice_policy: { $ref: '#/$defs/GrantNoticePolicy' },
  },
  required: ['person_id', 'account_id', 'group_id', 'expires_at', 'notice_policy'],
  title: 'GrantInputs',
  type: 'object',
};
const effectStates = ['pending', 'complete', 'failed', 'uncertain'];
const accessOutputs = {
  $defs: {
    AccessGrantReceipt: {
      additionalProperties: false,
      description: 'API-owned effect evidence, not permission to invoke a directory provider.',
      properties: {
        id: { format: 'uuid', title: 'Id', type: 'string' },
        state: { enum: ['active', 'expired', 'revoked'], title: 'State', type: 'string' },
        apply_state: {
          enum: ['pending', 'applied', 'recorded', 'failed'],
          title: 'Apply State',
          type: 'string',
        },
        ownership: { enum: ['unknown', 'urm', 'adopted'], title: 'Ownership', type: 'string' },
        expires_at: grantInputs.properties.expires_at,
        applied_at: { anyOf: [{ type: 'string' }, { type: 'null' }], title: 'Applied At' },
        revoked_at: { anyOf: [{ type: 'string' }, { type: 'null' }], title: 'Revoked At' },
        membership_removed_at: {
          anyOf: [{ type: 'string' }, { type: 'null' }],
          title: 'Membership Removed At',
        },
        write_in_flight: { title: 'Write In Flight', type: 'boolean' },
        required_write: {
          anyOf: [{ enum: ['apply', 'remove'], type: 'string' }, { type: 'null' }],
          title: 'Required Write',
        },
        effect_state: { enum: effectStates, title: 'Effect State', type: 'string' },
        reason_code: { anyOf: [{ type: 'string' }, { type: 'null' }], title: 'Reason Code' },
      },
      required: [
        'id',
        'state',
        'apply_state',
        'ownership',
        'expires_at',
        'applied_at',
        'revoked_at',
        'membership_removed_at',
        'write_in_flight',
        'required_write',
        'effect_state',
        'reason_code',
      ],
      title: 'AccessGrantReceipt',
      type: 'object',
    },
  },
  additionalProperties: false,
  description: 'Immutable command identity plus current, bounded effect status.',
  properties: {
    command_id: { format: 'uuid', title: 'Command Id', type: 'string' },
    action: {
      enum: ['access.grant', 'access.adopt', 'access.renew', 'access.revoke'],
      title: 'Action',
      type: 'string',
    },
    grant_ids: { items: { format: 'uuid', type: 'string' }, title: 'Grant Ids', type: 'array' },
    command_state: { enum: effectStates, title: 'Command State', type: 'string' },
    grants: { items: { $ref: '#/$defs/AccessGrantReceipt' }, title: 'Grants', type: 'array' },
  },
  required: ['command_id', 'action', 'grant_ids', 'command_state', 'grants'],
  title: 'AccessActionResult',
  type: 'object',
};
const singleGrantOutputs = {
  $defs: accessOutputs.$defs,
  additionalProperties: false,
  description: 'Public result for a proved single-grant command.',
  properties: {
    command_id: { format: 'uuid', title: 'Command Id', type: 'string' },
    action: {
      enum: ['access.grant', 'access.adopt', 'access.renew'],
      title: 'Action',
      type: 'string',
    },
    command_state: { const: 'complete', title: 'Command State', type: 'string' },
    grant: { $ref: '#/$defs/AccessGrantReceipt' },
  },
  required: ['command_id', 'action', 'command_state', 'grant'],
  title: 'SingleGrantActionResult',
  type: 'object',
};
const accessSchemas = [
  {
    name: 'access.grant',
    description: 'Grant managed membership through the current process authority.',
    inputs_schema: grantInputs,
  },
  {
    name: 'access.adopt',
    description: 'Explicitly accept management of an existing membership.',
    inputs_schema: {
      ...grantInputs,
      title: 'AdoptInputs',
      properties: {
        ...grantInputs.properties,
        accept_management: { const: true, title: 'Accept Management', type: 'boolean' },
      },
      required: [...grantInputs.required, 'accept_management'],
    },
  },
  {
    name: 'access.renew',
    description: 'Renew a managed grant with a complete notice policy.',
    inputs_schema: {
      $defs: noticeDefinitions,
      additionalProperties: false,
      properties: {
        person_id: grantInputs.properties.person_id,
        grant_id: { format: 'uuid', title: 'Grant Id', type: 'string' },
        expires_at: { title: 'Expires At', type: 'string' },
        notice_policy: grantInputs.properties.notice_policy,
      },
      required: ['person_id', 'grant_id', 'expires_at', 'notice_policy'],
      title: 'RenewInputs',
      type: 'object',
    },
  },
  {
    name: 'access.revoke',
    description: 'Revoke a grant or all managed grants of a person.',
    inputs_schema: {
      additionalProperties: false,
      properties: {
        person_id: grantInputs.properties.person_id,
        scope: { enum: ['grant', 'person'], title: 'Scope', type: 'string' },
        grant_id: {
          anyOf: [{ format: 'uuid', type: 'string' }, { type: 'null' }],
          default: null,
          title: 'Grant Id',
        },
      },
      required: ['person_id', 'scope'],
      title: 'RevokeInputs',
      type: 'object',
    },
  },
];

/** Поля ссылки на ресурс: общие для `ResourceRef` и `ResourceCollectionRef`. */
const resourceTypeProperty = {
  maxLength: 128,
  minLength: 1,
  pattern: '^[a-z][a-z0-9_.-]*$',
  title: 'Resource Type',
  type: 'string',
};

const sourceIdProperty = {
  format: 'uuid',
  title: 'Source Id',
  type: 'string',
};

const resourceResourceRef = {
  additionalProperties: false,
  properties: {
    external_id: {
      maxLength: 2048,
      minLength: 1,
      title: 'External Id',
      type: 'string',
    },
    resource_type: resourceTypeProperty,
    source_id: sourceIdProperty,
  },
  required: ['source_id', 'resource_type', 'external_id'],
  title: 'ResourceRef',
  type: 'object',
};

const resourceActions: ActionDefinition[] = [
  {
    content_digest: 'sha256:52416f5b218e2446e0c4000955b52b57fdfdd5dc135e7862f5a9bc50b95da293',
    description: 'Execute the operation through its current policy and durable effect lease.',
    form_check: false,
    inputs_schema: {
      additionalProperties: false,
      properties: {
        operation_id: {
          format: 'uuid',
          title: 'Resource operation ID',
          type: 'string',
        },
      },
      required: ['operation_id'],
      title: 'ExecuteResourceOperation',
      type: 'object',
    },
    name: 'resource.execute',
    outputs_schema: {
      $defs: {
        JsonValue: {},
        ResourceFreshness: {
          additionalProperties: false,
          properties: {
            expires_at: {
              anyOf: [
                {
                  format: 'date-time',
                  type: 'string',
                },
                {
                  type: 'null',
                },
              ],
              default: null,
              title: 'Expires At',
            },
            observed_at: {
              format: 'date-time',
              title: 'Observed At',
              type: 'string',
            },
            origin: {
              enum: ['live', 'snapshot'],
              title: 'Origin',
              type: 'string',
            },
          },
          required: ['origin', 'observed_at'],
          title: 'ResourceFreshness',
          type: 'object',
        },
        ResourceObject: {
          additionalProperties: false,
          properties: {
            attributes: {
              additionalProperties: {
                $ref: '#/$defs/JsonValue',
              },
              title: 'Attributes',
              type: 'object',
            },
            freshness: {
              $ref: '#/$defs/ResourceFreshness',
            },
            redacted_fields: {
              default: [],
              items: {
                maxLength: 128,
                minLength: 1,
                pattern: '^[a-z][a-z0-9_.-]*$',
                type: 'string',
              },
              title: 'Redacted Fields',
              type: 'array',
            },
            ref: {
              $ref: '#/$defs/ResourceRef',
            },
            supported_operations: {
              default: [],
              items: {
                maxLength: 128,
                minLength: 1,
                pattern: '^[a-z][a-z0-9_.-]*$',
                type: 'string',
              },
              title: 'Supported Operations',
              type: 'array',
            },
            unavailable_fields: {
              default: [],
              items: {
                maxLength: 128,
                minLength: 1,
                pattern: '^[a-z][a-z0-9_.-]*$',
                type: 'string',
              },
              title: 'Unavailable Fields',
              type: 'array',
            },
            version: {
              anyOf: [
                {
                  maxLength: 2048,
                  minLength: 1,
                  type: 'string',
                },
                {
                  type: 'null',
                },
              ],
              default: null,
              title: 'Version',
            },
          },
          required: ['ref', 'freshness'],
          title: 'ResourceObject',
          type: 'object',
        },
        ResourceRef: resourceResourceRef,
      },
      additionalProperties: false,
      properties: {
        changed_attributes: {
          default: [],
          items: {
            maxLength: 128,
            minLength: 1,
            pattern: '^[a-z][a-z0-9_.-]*$',
            type: 'string',
          },
          title: 'Changed Attributes',
          type: 'array',
        },
        resource: {
          anyOf: [
            {
              $ref: '#/$defs/ResourceObject',
            },
            {
              type: 'null',
            },
          ],
          default: null,
        },
        status: {
          enum: ['applied', 'unchanged'],
          title: 'Status',
          type: 'string',
        },
      },
      required: ['status'],
      title: 'ResourceOperationResult',
      type: 'object',
    },
    package: 'urm-resource-operations',
    undo: null,
    provider_kinds: [],
  },
  {
    content_digest: 'sha256:52416f5b218e2446e0c4000955b52b57fdfdd5dc135e7862f5a9bc50b95da293',
    description: 'Plan intent through the managed run activity.',
    form_check: false,
    inputs_schema: {
      $defs: {
        ExactVersion: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'exact',
              title: 'Kind',
              type: 'string',
            },
            version: {
              maxLength: 2048,
              minLength: 1,
              title: 'Version',
              type: 'string',
            },
          },
          required: ['kind', 'version'],
          title: 'ExactVersion',
          type: 'object',
        },
        ObserveVersion: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'observe',
              title: 'Kind',
              type: 'string',
            },
          },
          required: ['kind'],
          title: 'ObserveVersion',
          type: 'object',
        },
        ResourceCollectionRef: {
          additionalProperties: false,
          properties: {
            resource_type: resourceTypeProperty,
            source_id: sourceIdProperty,
          },
          required: ['source_id', 'resource_type'],
          title: 'ResourceCollectionRef',
          type: 'object',
        },
        ResourceCollectionTarget: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'collection',
              title: 'Kind',
              type: 'string',
            },
            ref: {
              $ref: '#/$defs/ResourceCollectionRef',
            },
          },
          required: ['kind', 'ref'],
          title: 'ResourceCollectionTarget',
          type: 'object',
        },
        ResourceIntentBoolean: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'boolean',
              title: 'Kind',
              type: 'string',
            },
            value: {
              title: 'Value',
              type: 'boolean',
            },
          },
          required: ['kind', 'value'],
          title: 'ResourceIntentBoolean',
          type: 'object',
        },
        ResourceIntentDatetime: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'datetime',
              title: 'Kind',
              type: 'string',
            },
            value: {
              format: 'date-time',
              title: 'Value',
              type: 'string',
            },
          },
          required: ['kind', 'value'],
          title: 'ResourceIntentDatetime',
          type: 'object',
        },
        ResourceIntentInteger: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'integer',
              title: 'Kind',
              type: 'string',
            },
            value: {
              title: 'Value',
              type: 'integer',
            },
          },
          required: ['kind', 'value'],
          title: 'ResourceIntentInteger',
          type: 'object',
        },
        ResourceIntentNull: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'null',
              title: 'Kind',
              type: 'string',
            },
            value: {
              title: 'Value',
              type: 'null',
            },
          },
          required: ['kind', 'value'],
          title: 'ResourceIntentNull',
          type: 'object',
        },
        ResourceIntentNumber: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'number',
              title: 'Kind',
              type: 'string',
            },
            value: {
              title: 'Value',
              type: 'number',
            },
          },
          required: ['kind', 'value'],
          title: 'ResourceIntentNumber',
          type: 'object',
        },
        ResourceIntentReference: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'reference',
              title: 'Kind',
              type: 'string',
            },
            value: {
              $ref: '#/$defs/ResourceRef',
            },
          },
          required: ['kind', 'value'],
          title: 'ResourceIntentReference',
          type: 'object',
        },
        ResourceIntentReferenceList: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'reference_list',
              title: 'Kind',
              type: 'string',
            },
            value: {
              items: {
                $ref: '#/$defs/ResourceRef',
              },
              title: 'Value',
              type: 'array',
            },
          },
          required: ['kind', 'value'],
          title: 'ResourceIntentReferenceList',
          type: 'object',
        },
        ResourceIntentString: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'string',
              title: 'Kind',
              type: 'string',
            },
            value: {
              title: 'Value',
              type: 'string',
            },
          },
          required: ['kind', 'value'],
          title: 'ResourceIntentString',
          type: 'object',
        },
        ResourceIntentStringList: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'string_list',
              title: 'Kind',
              type: 'string',
            },
            value: {
              items: {
                type: 'string',
              },
              title: 'Value',
              type: 'array',
            },
          },
          required: ['kind', 'value'],
          title: 'ResourceIntentStringList',
          type: 'object',
        },
        ResourceObjectTarget: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'object',
              title: 'Kind',
              type: 'string',
            },
            ref: {
              $ref: '#/$defs/ResourceRef',
            },
          },
          required: ['kind', 'ref'],
          title: 'ResourceObjectTarget',
          type: 'object',
        },
        ResourceRef: resourceResourceRef,
      },
      additionalProperties: false,
      properties: {
        operation: {
          maxLength: 128,
          minLength: 1,
          pattern: '^[a-z][a-z0-9_.-]*$',
          title: 'Operation',
          type: 'string',
        },
        required_guarantee: {
          enum: ['backend_atomic', 'observed_precondition', 'create', 'read_only', 'access_owner'],
          title: 'Required Guarantee',
          type: 'string',
        },
        secret_refs: {
          patternProperties: {
            '^[a-z][a-z0-9_.-]*$': {
              format: 'urm-secret-ref',
              type: 'string',
            },
          },
          propertyNames: {
            maxLength: 128,
            minLength: 1,
          },
          title: 'Secret Refs',
          type: 'object',
        },
        target: {
          discriminator: {
            mapping: {
              collection: '#/$defs/ResourceCollectionTarget',
              object: '#/$defs/ResourceObjectTarget',
            },
            propertyName: 'kind',
          },
          oneOf: [
            {
              $ref: '#/$defs/ResourceObjectTarget',
            },
            {
              $ref: '#/$defs/ResourceCollectionTarget',
            },
          ],
          title: 'Target',
        },
        values: {
          patternProperties: {
            '^[a-z][a-z0-9_.-]*$': {
              discriminator: {
                mapping: {
                  boolean: '#/$defs/ResourceIntentBoolean',
                  datetime: '#/$defs/ResourceIntentDatetime',
                  integer: '#/$defs/ResourceIntentInteger',
                  null: '#/$defs/ResourceIntentNull',
                  number: '#/$defs/ResourceIntentNumber',
                  reference: '#/$defs/ResourceIntentReference',
                  reference_list: '#/$defs/ResourceIntentReferenceList',
                  string: '#/$defs/ResourceIntentString',
                  string_list: '#/$defs/ResourceIntentStringList',
                },
                propertyName: 'kind',
              },
              oneOf: [
                {
                  $ref: '#/$defs/ResourceIntentString',
                },
                {
                  $ref: '#/$defs/ResourceIntentInteger',
                },
                {
                  $ref: '#/$defs/ResourceIntentNumber',
                },
                {
                  $ref: '#/$defs/ResourceIntentBoolean',
                },
                {
                  $ref: '#/$defs/ResourceIntentDatetime',
                },
                {
                  $ref: '#/$defs/ResourceIntentStringList',
                },
                {
                  $ref: '#/$defs/ResourceIntentReference',
                },
                {
                  $ref: '#/$defs/ResourceIntentReferenceList',
                },
                {
                  $ref: '#/$defs/ResourceIntentNull',
                },
              ],
            },
          },
          propertyNames: {
            maxLength: 128,
            minLength: 1,
          },
          title: 'Values',
          type: 'object',
        },
        version: {
          anyOf: [
            {
              discriminator: {
                mapping: {
                  exact: '#/$defs/ExactVersion',
                  observe: '#/$defs/ObserveVersion',
                },
                propertyName: 'kind',
              },
              oneOf: [
                {
                  $ref: '#/$defs/ObserveVersion',
                },
                {
                  $ref: '#/$defs/ExactVersion',
                },
              ],
            },
            {
              type: 'null',
            },
          ],
          default: null,
          title: 'Version',
        },
      },
      required: ['target', 'operation', 'required_guarantee'],
      title: 'ResourceOperationIntent',
      type: 'object',
    },
    name: 'resource.plan',
    outputs_schema: {
      $defs: {
        JsonValue: {},
        ResourceExpectationAbsent: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'absent',
              title: 'Kind',
              type: 'string',
            },
          },
          required: ['kind'],
          title: 'ResourceExpectationAbsent',
          type: 'object',
        },
        ResourceExpectationPresent: {
          additionalProperties: false,
          properties: {
            kind: {
              const: 'present',
              title: 'Kind',
              type: 'string',
            },
            value: {
              $ref: '#/$defs/JsonValue',
            },
          },
          required: ['kind', 'value'],
          title: 'ResourceExpectationPresent',
          type: 'object',
        },
        ResourcePlan: {
          additionalProperties: false,
          properties: {
            allowed_attributes: {
              items: {
                maxLength: 128,
                minLength: 1,
                pattern: '^[a-z][a-z0-9_.-]*$',
                type: 'string',
              },
              title: 'Allowed Attributes',
              type: 'array',
            },
            changes: {
              items: {
                $ref: '#/$defs/ResourcePlanChange',
              },
              title: 'Changes',
              type: 'array',
            },
            guarantee: {
              enum: [
                'backend_atomic',
                'observed_precondition',
                'create',
                'read_only',
                'access_owner',
              ],
              title: 'Guarantee',
              type: 'string',
            },
            limitations: {
              items: {
                enum: ['external_writer_race', 'destination_parent_metadata'],
                type: 'string',
              },
              title: 'Limitations',
              type: 'array',
            },
            preconditions: {
              $ref: '#/$defs/ResourcePreconditions',
            },
            serialization: {
              enum: ['urm_object', 'none'],
              title: 'Serialization',
              type: 'string',
            },
          },
          required: [
            'guarantee',
            'allowed_attributes',
            'preconditions',
            'serialization',
            'limitations',
            'changes',
          ],
          title: 'ResourcePlan',
          type: 'object',
        },
        ResourcePlanChange: {
          additionalProperties: false,
          properties: {
            after: {
              $ref: '#/$defs/JsonValue',
              default: null,
            },
            attribute: {
              maxLength: 128,
              minLength: 1,
              pattern: '^[a-z][a-z0-9_.-]*$',
              title: 'Attribute',
              type: 'string',
            },
            before: {
              $ref: '#/$defs/JsonValue',
              default: null,
            },
            redacted: {
              title: 'Redacted',
              type: 'boolean',
            },
          },
          required: ['attribute', 'redacted'],
          title: 'ResourcePlanChange',
          type: 'object',
        },
        ResourcePreconditions: {
          additionalProperties: false,
          properties: {
            expectations: {
              patternProperties: {
                '^[a-z][a-z0-9_.-]*$': {
                  discriminator: {
                    mapping: {
                      absent: '#/$defs/ResourceExpectationAbsent',
                      present: '#/$defs/ResourceExpectationPresent',
                    },
                    propertyName: 'kind',
                  },
                  oneOf: [
                    {
                      $ref: '#/$defs/ResourceExpectationPresent',
                    },
                    {
                      $ref: '#/$defs/ResourceExpectationAbsent',
                    },
                  ],
                },
              },
              propertyNames: {
                maxLength: 128,
                minLength: 1,
              },
              title: 'Expectations',
              type: 'object',
            },
            version: {
              anyOf: [
                {
                  maxLength: 2048,
                  minLength: 1,
                  type: 'string',
                },
                {
                  type: 'null',
                },
              ],
              default: null,
              title: 'Version',
            },
          },
          title: 'ResourcePreconditions',
          type: 'object',
        },
      },
      additionalProperties: false,
      properties: {
        operation_id: {
          format: 'uuid',
          title: 'Operation Id',
          type: 'string',
        },
        plan: {
          $ref: '#/$defs/ResourcePlan',
        },
      },
      required: ['operation_id', 'plan'],
      title: 'ResourcePlanReceipt',
      type: 'object',
    },
    package: 'urm-resource-operations',
    undo: null,
    provider_kinds: [],
  },
];

/** Canonical mock API rows; provider-less access actions are not directory providers. */
export const actionCatalog: ActionDefinition[] = [
  ...resourceActions,
  ...[
    ...providerActions,
    ...[['mail.create_mailbox', 'mail.check_mailbox_create']].map(([create, check]) => {
      const original = requireFixture(
        providerActions.find((item) => item.name === create),
        'check identity inputs',
      );
      return {
        ...original,
        name: check ?? '',
        form_check: true,
        inputs: original.inputs.filter((input) => input.name !== 'password'),
      };
    }),
  ].map((action) => {
    const provider = requireFixture(
      providers.find((item) => item.kind === action.provider_kind),
      'action provider',
    );
    return {
      name: action.name,
      description: action.title,
      package: provider.package,
      content_digest: provider.content_digest,
      ...(provider.distribution_version === undefined
        ? {}
        : { distribution_version: provider.distribution_version }),
      form_check: action.form_check === true,
      provider_kinds: [action.provider_kind],
      undo: null,
      inputs_schema: {
        type: 'object',
        required: action.inputs.filter((input) => input.required).map((input) => input.name),
        properties: Object.fromEntries(
          action.inputs.map((input) => [
            input.name,
            {
              type: input.type,
              ...(input.type === 'array' ? { items: { type: 'string' } } : {}),
              ...(input.secret ? { format: 'urm-secret-ref' } : {}),
            },
          ]),
        ),
      },
      outputs_schema: null,
    };
  }),
  ...accessSchemas.map((action) => ({
    ...action,
    package: 'urm-access',
    ...mockPluginIdentity,
    form_check: false,
    provider_kinds: [],
    undo: null,
    outputs_schema: action.name === 'access.revoke' ? accessOutputs : singleGrantOutputs,
  })),
  {
    name: 'access.resolve_account',
    package: 'urm-access',
    ...mockPluginIdentity,
    description: 'Resolve authoritative inventory IDs for the pinned selector.',
    form_check: false,
    provider_kinds: [],
    undo: null,
    inputs_schema: {
      $defs: {
        ExternalSelector: {
          additionalProperties: false,
          description: 'Directory identity: the pinned source and the canonical directory UUID.',
          properties: {
            kind: { const: 'external', title: 'Kind', type: 'string' },
            source_id: { format: 'uuid', title: 'Source Id', type: 'string' },
            external_id: { title: 'External Id', type: 'string' },
          },
          required: ['kind', 'source_id', 'external_id'],
          title: 'ExternalSelector',
          type: 'object',
        },
        RegistrySelector: {
          additionalProperties: false,
          description: 'Already-known inventory account, selected by its authoritative IDs.',
          properties: {
            kind: { const: 'registry', title: 'Kind', type: 'string' },
            account_id: { format: 'uuid', title: 'Account Id', type: 'string' },
            person_id: { format: 'uuid', title: 'Person Id', type: 'string' },
            source_id: { format: 'uuid', title: 'Source Id', type: 'string' },
          },
          required: ['kind', 'account_id', 'person_id', 'source_id'],
          title: 'RegistrySelector',
          type: 'object',
        },
      },
      additionalProperties: false,
      properties: {
        selector: {
          discriminator: {
            mapping: {
              external: '#/$defs/ExternalSelector',
              registry: '#/$defs/RegistrySelector',
            },
            propertyName: 'kind',
          },
          oneOf: [{ $ref: '#/$defs/ExternalSelector' }, { $ref: '#/$defs/RegistrySelector' }],
          title: 'Selector',
        },
      },
      required: ['selector'],
      title: 'ResolveAccountInputs',
      type: 'object',
    },
    outputs_schema: {
      additionalProperties: false,
      description: 'Authoritative inventory IDs; the worker never infers account identity.',
      properties: {
        person_id: grantInputs.properties.person_id,
        account_id: grantInputs.properties.account_id,
        source_id: { format: 'uuid', title: 'Source Id', type: 'string' },
        external_id: { title: 'External Id', type: 'string' },
      },
      required: ['person_id', 'account_id', 'source_id', 'external_id'],
      title: 'ResolvedAccount',
      type: 'object',
    },
  },
];

// The lightweight dev graph validator needs only field presence/array/secret
// metadata. Its view is derived from the same catalog, not another wire schema.
export const actions = actionCatalog.map((action) => {
  const schema = action.inputs_schema as {
    properties: Record<string, Record<string, unknown>>;
    required: string[];
  };
  const properties = schema.properties;
  const required = schema.required;
  return {
    name: action.name,
    inputs: Object.entries(properties).map(([name, field]) => ({
      name,
      required: required.includes(name),
      secret: field.format === 'urm-secret-ref',
      type: typeof field.type === 'string' ? field.type : 'object',
    })),
  };
});

/* -------------------------------- Процессы -------------------------------- */

export interface DbForm {
  id: string;
  name: string;
  title: string;
  schema: Record<string, unknown>;
  revision: number;
  published: boolean;
  created_at: string;
  updated_at: string;
}

export const forms: DbForm[] = [];
export const formByName = (name: string) => forms.find((form) => form.name === name);

/** Demo pins use the same action identities as the mock plugin catalog. */
export function freezeTemplate(body: Template['body']) {
  const resolve = (definition: NonNullable<Template['body']['launch_form']>) => {
    if (definition.kind === 'inline')
      return { schema: structuredClone(definition.schema), origin: { kind: 'inline' } };
    const form = formByName(definition.name);
    if (!form?.published) throw new Error('форма не опубликована');
    return {
      schema: structuredClone(form.schema),
      origin: { kind: 'catalog', name: form.name, revision: form.revision },
    };
  };
  if (!body.launch_form) throw new Error('нужна форма запуска');
  const executable = (name: string) => {
    const action = actionCatalog.find((entry) => entry.name === name);
    if (!action) throw new Error('действие не найдено');
    return {
      name: action.name,
      package: action.package,
      content_digest: action.content_digest,
      inputs_schema: action.inputs_schema,
      outputs_schema: action.outputs_schema,
      form_check: action.form_check,
    };
  };

  const executableActions = body.nodes
    .filter((node) => node.type === 'action')
    .map((node) => {
      const action = actionCatalog.find((entry) => entry.name === node.action);
      if (!action) throw new Error('действие не найдено');
      return { ...executable(action.name), undo: action.undo ? executable(action.undo) : null };
    });
  const launchForm = resolve(body.launch_form);
  const lateForms = body.nodes
    .filter((node) => node.type === 'form')
    .map((node) => {
      if (!node.form) throw new Error('нужна поздняя форма');
      return { id: node.id, form: resolve(node.form) };
    });
  return {
    state: 'pinned',
    actions: executableActions,
    launch_form: launchForm.schema,
    launch_form_origin: launchForm.origin,
    late_forms: Object.fromEntries(lateForms.map(({ id, form }) => [id, form.schema])),
    late_form_origins: Object.fromEntries(lateForms.map(({ id, form }) => [id, form.origin])),
  };
}

export interface DbTemplate extends Omit<Template, 'execution_manifest'> {
  id: string;
  created_at: string;
  execution_manifest: ReturnType<typeof freezeTemplate> | null;
  resource_context?: ResourceLaunchContract;
}

export const templates: DbTemplate[] = CATALOG_TEMPLATES.map((t) => ({
  id: uuid(),
  name: t.name,
  revision: 1,
  published: !t.draft,
  body: structuredClone(t.body),
  execution_manifest: t.draft ? null : freezeTemplate(t.body),
  created_at: iso(daysAgo(60)),
  updated_at: iso(daysAgo(t.draft ? 2 : 60)),
}));

const resourceFixtureForm = {
  type: 'object',
  properties: {
    source_id: { type: 'string', title: 'Source ID' },
    resource_type: { type: 'string', title: 'Resource type' },
    external_id: { type: 'string', title: 'External ID' },
    note: { type: 'string', title: 'Note' },
  },
  required: ['source_id', 'resource_type', 'external_id'],
};
const resourceFixtureBody: ProcessBody = {
  schema_version: 1,
  start: 'capture',
  nodes: [{ id: 'capture', type: 'set', values: { external_id: '{{ form.external_id }}' } }],
  edges: [],
  launch_form: { kind: 'inline', schema: resourceFixtureForm },
};
templates.push({
  id: uuid(),
  name: 'resource-context-example',
  revision: 1,
  published: true,
  body: resourceFixtureBody,
  execution_manifest: freezeTemplate(resourceFixtureBody),
  created_at: iso(now()),
  updated_at: iso(now()),
  resource_context: {
    accepts: [{ provider_kind: 'directory.ldap', resource_type: 'user' }],
    bindings: {
      source_id: 'source_id',
      resource_type: 'resource_type',
      external_id: 'external_id',
    },
    plan_nodes: [],
  },
});

export const templateByName = (name: string) => templates.find((t) => t.name === name);

export interface DbSchedule extends Schedule {
  template_id: string;
  template_revision: number;
}

export const schedules: DbSchedule[] = [
  {
    id: uuid(),
    template_name: 'access-revoke',
    template_id: requireFixture(templateByName('access-revoke'), 'scheduled template').id,
    template_revision: requireFixture(templateByName('access-revoke'), 'scheduled template')
      .revision,
    every_seconds: 86400,
    variables: { source: 'ad-head' },
    enabled: true,
    created_by: ADMIN_PRINCIPAL.subject,
    last_run: null,
    created_at: iso(daysAgo(40)),
    updated_at: iso(daysAgo(40)),
  },
  {
    id: uuid(),
    template_name: 'password-reset',
    template_id: requireFixture(templateByName('password-reset'), 'scheduled template').id,
    template_revision: requireFixture(templateByName('password-reset'), 'scheduled template')
      .revision,
    every_seconds: 3600,
    variables: { source: 'mail-main' },
    enabled: false,
    created_by: ADMIN_PRINCIPAL.subject,
    last_run: null,
    created_at: iso(daysAgo(12)),
    updated_at: iso(daysAgo(4)),
  },
];

/* --------------------------------- Запуски -------------------------------- */

export interface DbRun extends RunSummary {
  steps: MockRunStep[];
  graph_body: ProcessBody | null;
  /** URM-STUB(dev): для «живого» запуска шаги открываются по времени. */
  live_started_ms?: number;
}

export type MockRunStep = RunStep;
export type MockRunStepAttempt = MockRunStep['attempts'][number];
type MockStepStatus = MockRunStep['status'];

function stepDetail(type: string, name: string, status: MockStepStatus): string | null {
  if (type === 'urm.sync-source' && name === 'persist') {
    return `accounts=${String(faker.number.int({ min: 1, max: 400 }))}, groups=${String(faker.number.int({ min: 0, max: 30 }))}, memberships=${String(faker.number.int({ min: 0, max: 900 }))}`;
  }
  if (status === 'failed') return 'ldap: dial tcp dc-legacy.romashka.local:636: i/o timeout';
  return null;
}

function stepsFor(type: string, status: RunSummary['status'], startedAt: Date): MockRunStep[] {
  const template = templates.find((t) =>
    type === 'urm.person-offboarding' ? t.name === 'offboarding' : t.name === 'onboarding',
  );
  let names: string[];
  if (type === 'urm.sync-source')
    names = ['fetch-accounts', 'fetch-groups', 'fetch-memberships', 'persist'];
  else if (type === 'urm.people-create')
    names = ['create-user', 'wait-replication', 'create-mailbox', 'notify'];
  else if (type === 'urm.grant-lifecycle' || type === 'urm.access-expiry-timer')
    names = ['scan-grants', 'notify-approaching', 'revoke-expired'];
  else names = template ? template.body.nodes.map((n) => n.id) : ['step-1', 'step-2'];

  const failIndex = status === 'failed' ? names.length - 1 : -1;
  const cancelIndex = status === 'canceled' ? Math.max(1, names.length - 2) : -1;

  return names.map((name, i) => {
    const start = new Date(startedAt.getTime() + i * 4000);
    let stepStatus: MockStepStatus = 'succeeded';
    if (failIndex === i) stepStatus = 'failed';
    else if (failIndex >= 0 && i > failIndex) stepStatus = 'planned';
    else if (cancelIndex >= 0 && i >= cancelIndex) stepStatus = 'planned';
    const attempt = stepStatus === 'failed' ? 2 : 1;
    const maxAttempts = stepStatus === 'failed' ? 3 : 1;
    const finishedAt = stepStatus === 'planned' ? null : iso(new Date(start.getTime() + 3200));
    const inputs =
      stepStatus === 'planned'
        ? null
        : { source: faker.helpers.arrayElement(sources).name, password: '[redacted]' };
    const outputs =
      stepStatus === 'succeeded'
        ? {
            dn: `CN=${faker.helpers.arrayElement(people).display_name},OU=ИТ,DC=romashka,DC=local`,
            changed: faker.number.int({ min: 0, max: 12 }),
          }
        : null;
    // Только записанные попытки; ordinal совпадает с полем attempt, лишних нет.
    const attempts: MockRunStepAttempt[] = Array.from({ length: attempt }, (_, index) => ({
      id: uuid(),
      attempt: index + 1,
      max_attempts: maxAttempts,
      status: index + 1 === attempt ? stepStatus : 'failed',
      started_at: iso(new Date(start.getTime() - (attempt - index - 1) * 3000)),
      finished_at: index + 1 === attempt ? finishedAt : iso(new Date(start.getTime() - 100)),
      detail: stepDetail(type, name, index + 1 === attempt ? stepStatus : 'failed'),
      inputs,
      outputs: index + 1 === attempt ? outputs : null,
    }));
    return {
      id: uuid(),
      name,
      node_id: name,
      phase: 'execution' as const,
      form_wait_id: null,
      status: stepStatus,
      attempt,
      max_attempts: maxAttempts,
      started_at: iso(start),
      finished_at: finishedAt,
      detail: stepDetail(type, name, stepStatus),
      inputs,
      outputs,
      attempts,
    };
  });
}

export const runs: DbRun[] = [];

function runError(status: RunSummary['status']): string | null {
  if (status === 'failed') return 'ldap: dial tcp dc-legacy.romashka.local:636: i/o timeout';
  if (status === 'canceled') return 'отменён оператором, выполненные действия откачены';
  return null;
}

function pushRun(opts: {
  type: string;
  status: RunSummary['status'];
  startedAt: Date;
  templateName?: string | null;
  sourceName?: string | null;
  dryRun?: boolean;
  scheduleId?: string | null;
}): DbRun {
  const src = opts.sourceName ? sourceByName(opts.sourceName) : null;
  const steps = stepsFor(opts.type, opts.status, opts.startedAt);
  const tpl = opts.templateName ? templateByName(opts.templateName) : null;
  const run: DbRun = {
    id: uuid(),
    workflow_type: opts.type,
    template_name: opts.templateName ?? null,
    template_revision: tpl?.revision ?? null,
    schedule_id: opts.scheduleId ?? null,
    is_dry_run: opts.dryRun ?? false,
    source_id: src?.id ?? null,
    source_name: src?.name ?? null,
    status: opts.status,
    started_at: iso(opts.startedAt),
    finished_at:
      opts.status === 'running'
        ? null
        : iso(new Date(opts.startedAt.getTime() + steps.length * 4200)),
    error: runError(opts.status),
    payload_cleaned_at: null,
    payload_cleanup_available: opts.status !== 'running',
    payload_cleanup_unavailable_reason: opts.status === 'running' ? 'running' : null,
    cancel_requested_at:
      opts.status === 'canceled' ? iso(new Date(opts.startedAt.getTime() + 6000)) : null,
    cancel_requested_by:
      opts.status === 'canceled'
        ? { subject: ADMIN_PRINCIPAL.subject, display_name: ADMIN_PRINCIPAL.display_name }
        : null,
    temporal_workflow_id: `${opts.type}:${faker.string.alphanumeric(10)}`,
    temporal_run_id: uuid(),
    template_run_request_id: tpl ? uuid() : null,
    graph_body: tpl ? structuredClone(tpl.body) : null,
    steps,
  };
  runs.push(run);
  return run;
}

for (let i = 0; i < 140; i++) {
  const type = faker.helpers.weightedArrayElement([
    { weight: 6, value: 'urm.run-template' },
    { weight: 3, value: 'urm.run-scheduled-template' },
    { weight: 5, value: 'urm.sync-source' },
    { weight: 3, value: 'urm.person-offboarding' },
    { weight: 3, value: 'urm.people-create' },
    { weight: 2, value: 'urm.grant-lifecycle' },
    { weight: 2, value: 'urm.access-expiry-timer' },
    { weight: 1, value: 'urm.custom-plugin-flow' },
  ]);
  const status = faker.helpers.weightedArrayElement([
    { weight: 7, value: 'succeeded' as const },
    { weight: 2, value: 'failed' as const },
    { weight: 1, value: 'canceled' as const },
  ]);
  pushRun({
    type,
    status,
    startedAt: daysAgo(faker.number.float({ min: 0.02, max: 30 })),
    templateName:
      type === 'urm.run-template' || type === 'urm.run-scheduled-template'
        ? faker.helpers.arrayElement(templates).name
        : null,
    sourceName:
      type === 'urm.sync-source' ? faker.helpers.arrayElement(directorySources()).name : null,
    scheduleId:
      type === 'urm.run-scheduled-template'
        ? requireFixture(schedules[0], 'template schedule').id
        : null,
    dryRun: type === 'urm.run-template' && faker.number.int({ min: 0, max: 10 }) > 8,
  });
}

// свежие провалы за сутки — их показывает дашборд
for (let i = 0; i < 3; i++) {
  pushRun({
    type: i === 0 ? 'urm.sync-source' : 'urm.run-template',
    status: 'failed',
    startedAt: daysAgo(faker.number.float({ min: 0.05, max: 0.9 })),
    templateName: i === 0 ? null : 'onboarding',
    sourceName: i === 0 ? 'ad-legacy' : null,
  });
}

// живой запуск — шаги открываются по времени, SSE отдаёт их потоком
const liveRun = pushRun({
  type: 'urm.run-template',
  status: 'running',
  startedAt: new Date(Date.now() - 4000),
  templateName: 'onboarding',
});
liveRun.live_started_ms = Date.now();
for (const step of liveRun.steps) {
  step.status = 'planned';
  step.finished_at = null;
  step.outputs = null;
  for (const attempt of step.attempts) {
    attempt.status = 'planned';
    attempt.finished_at = null;
    attempt.outputs = null;
  }
}

export const runById = (id: string) => runs.find((r) => r.id === id);

/** Открывает шаги живого запуска по мере «выполнения». */
export function advanceLiveRuns() {
  for (const run of runs) {
    const startedAt = run.live_started_ms;
    if (run.status !== 'running' || startedAt === undefined) continue;
    const elapsed = Date.now() - startedAt;
    const perStep = 6000;
    run.steps.forEach((step, i) => {
      const startsAt = i * perStep;
      const endsAt = startsAt + perStep;
      const latest = step.attempts.at(-1);
      if (elapsed >= endsAt) {
        if (step.status !== 'succeeded') {
          step.status = 'succeeded';
          step.finished_at = iso(new Date(startedAt + endsAt));
          step.outputs = { dn: 'CN=Новиков Роман Петрович,OU=ИТ,DC=romashka,DC=local', changed: 1 };
          if (latest) {
            latest.status = 'succeeded';
            latest.finished_at = step.finished_at;
            latest.outputs = step.outputs;
          }
        }
      } else if (elapsed >= startsAt) {
        if (step.status === 'planned') {
          step.status = 'running';
          step.started_at = iso(new Date(startedAt + startsAt));
          step.inputs = { source: 'ad-head', password: '[redacted]' };
          if (latest) {
            latest.status = 'running';
            latest.started_at = step.started_at;
            latest.inputs = step.inputs;
          }
        }
      }
    });
    if (run.steps.every((s) => s.status === 'succeeded')) {
      run.status = 'succeeded';
      run.finished_at = iso(now());
    }
  }
}

/* --------------------------------- Логи шагов ------------------------------ */

/**
 * URM-STUB(dev): строки лога одной попытки шага. Детерминированы от ключа
 * (запуск, шаг, попытка), поэтому повторный опрос отдаёт те же seq и мок
 * проверяет дедупликацию на клиенте.
 */
const stepLogStore = new Map<string, RunStepLogItem[]>();

function seededRandom(seed: string): () => number {
  let state = 2_166_136_261;
  for (let index = 0; index < seed.length; index += 1) {
    state ^= seed.charCodeAt(index);
    state = Math.imul(state, 16_777_619);
  }
  return () => {
    state += 0x6d2b79f5;
    let value = Math.imul(state ^ (state >>> 15), 1 | state);
    value ^= value + Math.imul(value ^ (value >>> 7), 61 | value);
    return ((value ^ (value >>> 14)) >>> 0) / 4_294_967_296;
  };
}

export function stepLogById(
  runId: string,
  stepId: string,
  attempt: number,
  label: string,
): RunStepLogItem[] {
  const key = `${runId}:${stepId}:${String(attempt)}`;
  const cached = stepLogStore.get(key);
  if (cached) return cached;
  const random = seededRandom(key);
  const base = Date.now() - Math.floor(random() * 600_000);
  const count = 8 + Math.floor(random() * 14);
  const rows: RunStepLogItem[] = Array.from({ length: count }, (_, index) => {
    const seq = index + 1;
    let level = 'info';
    if (index > 0 && index % 9 === 0) level = 'warning';
    if (index > 0 && index % 13 === 0) level = 'error';
    const message = `${label}: попытка ${String(attempt)}: ${stepLogMessage(level, seq)}`;
    return { seq, at: iso(new Date(base + index * 500)), level, message, stream: 'log' };
  });
  stepLogStore.set(key, rows);
  return rows;
}

function stepLogMessage(level: string, seq: number): string {
  if (level === 'error') return 'источник недоступен, повтор';
  if (level === 'warning') return 'ответ медленнее ожидаемого';
  return `запись ${String(seq)} обработана`;
}

/* ---------------------------------- Аудит --------------------------------- */

const AUDIT_ACTIONS = [
  'auth.login',
  'person.create.requested',
  'person.create',
  'person.create.failed',
  'person.retire',
  'person.offboarding.retry',
  'access.grant.create',
  'access.grant.renew',
  'access.grant.revoke',
  'access.grant.applied',
  'access.grant.apply_failed',
  'access.grant.recorded',
  'access.grant.expired',
  'access.grant.membership_removed',
  'access.grant.membership_remove_failed',
  'source.create',
  'source.update',
  'source.delete',
  'source.sync_requested',
  'secret.create',
  'secret.delete',
  'template.create',
  'template.update',
  'template.publish',
  'template.catalog.publish',
  'template.schedule.create',
  'template.schedule.update',
  'template.schedule.delete',
  'run.cancel_requested',
  'settings.group_role_mapping.set',
  'settings.group_role_mapping.remove',
  'settings.group_role_mapping.bootstrap',
  'plugin.custom.action', // неизвестный код остаётся как есть
];

const ACTORS = [
  { subject: 'urm-admin@romashka.local', display_name: 'Ковалёва Анна Сергеевна' },
  { subject: 'helpdesk1@romashka.local', display_name: 'Гусев Пётр Иванович' },
  { subject: 'auditor@romashka.local', display_name: 'Носова Ирина Петровна' },
];

function auditTarget(action: string, person: (typeof people)[number]): string {
  if (action.startsWith('person')) return person.id;
  if (action.startsWith('access')) return faker.helpers.arrayElement(grants).id;
  if (action.startsWith('source')) return `source:${faker.helpers.arrayElement(sources).name}`;
  if (action.startsWith('secret')) return `secret:${faker.helpers.arrayElement(secrets).name}`;
  if (action.startsWith('template'))
    return `template:${faker.helpers.arrayElement(templates).name}`;
  if (action.startsWith('run')) return `run:${faker.helpers.arrayElement(runs).id}`;
  return `settings:group-role-mappings`;
}

export const auditEvents: AuditEvent[] = Array.from({ length: 460 }, () => {
  const action = faker.helpers.arrayElement(AUDIT_ACTIONS);
  const person = faker.helpers.arrayElement(people);
  return {
    id: uuid(),
    action,
    target: auditTarget(action, person),
    occurred_at: iso(daysAgo(faker.number.float({ min: 0, max: 45 }))),
    actor:
      action.startsWith('access.grant.applied') || action.includes('expired')
        ? null
        : faker.helpers.arrayElement(ACTORS),
  };
}).sort((a, b) => b.occurred_at.localeCompare(a.occurred_at));

export function addAudit(action: string, target: string) {
  auditEvents.unshift({
    id: uuid(),
    action,
    target,
    occurred_at: iso(now()),
    actor: requireFixture(ACTORS[0], 'audit actor'),
  });
}

/* -------------------------------- Настройки ------------------------------- */

export const roles: RoleDefinition[] = [
  {
    name: 'urm-admin',
    builtin: true,
    permissions: [
      'people.read',
      'people.create',
      'people.manage',
      'people.approve',
      'access.read',
      'access.manage',
      'sources.manage',
      'secrets.manage',
      'templates.publish',
      'runs.start',
      'schedules.manage',
      'runs.read',
      'runs.cancel',
      'runs.tools.cleanup',
      'audit.read',
      'settings.manage',
    ],
  },
  {
    name: 'urm-operator',
    builtin: true,
    permissions: [
      'people.read',
      'people.create',
      'people.manage',
      'access.read',
      'access.manage',
      'runs.read',
      'runs.start',
      'runs.cancel',
    ],
  },
  {
    name: 'urm-readonly',
    builtin: true,
    permissions: ['people.read', 'access.read', 'runs.read', 'audit.read'],
  },
];

/** Dev-only role used to reproduce settings administration without notification
 * publication or credential management. It is never part of the product role
 * catalogue served by `/api/settings/roles`. */
export const qaRoles: RoleDefinition[] = [
  {
    name: 'settings-only',
    builtin: false,
    permissions: ['sources.manage', 'settings.manage'],
  },
];

/** User-created roles in the dev mock; built-ins stay in `roles`. */
export const customRoles: RoleDefinition[] = [];

export const allRoles = (): RoleDefinition[] => [...roles, ...customRoles];

export const groupRoleMappings: GroupRoleMapping[] = [
  { group_name: 'urm-admin', role: 'urm-admin' },
  { group_name: 'urm-operator', role: 'urm-operator' },
  { group_name: 'urm-readonly', role: 'urm-readonly' },
];

export function replaceGroupRoleMappings(next: GroupRoleMapping[]) {
  groupRoleMappings.length = 0;
  groupRoleMappings.push(...next);
}

/* --------------------------- Заявки на создание --------------------------- */
// Очередь согласования: список `GET /api/people/requests` читает person_request,
// поэтому сид даёт по строке на каждое состояние, чтобы раздел не был пустым.
export const personRequestSeed: PersonRequest[] = [
  {
    id: uuid(),
    source_name: 'ad-head',
    login: 'i.petrov',
    given_name: 'Иван',
    surname: 'Петров',
    mail: 'i.petrov@romashka.local',
    state: 'pending_approval',
    person_id: null,
    error: null,
    requested_by: { subject: 'helpdesk@romashka.local', display_name: 'HelpDesk' },
    requested_at: iso(daysAgo(0.05)),
    decided_at: null,
    decided_by: null,
    reason: null,
    source_request_id: null,
  },
  {
    id: uuid(),
    source_name: 'ad-head',
    login: 'a.sidorova',
    given_name: 'Анна',
    surname: 'Сидорова',
    mail: 'a.sidorova@romashka.local',
    state: 'rejected',
    person_id: null,
    error: null,
    requested_by: { subject: 'helpdesk@romashka.local', display_name: 'HelpDesk' },
    requested_at: iso(daysAgo(1.2)),
    decided_at: iso(daysAgo(1)),
    decided_by: { subject: ADMIN_PRINCIPAL.subject, display_name: ADMIN_PRINCIPAL.display_name },
    reason: 'Дубликат существующей учётной записи',
    source_request_id: null,
  },
  {
    id: uuid(),
    source_name: 'ad-head',
    login: 'p.kuznetsov',
    given_name: 'Пётр',
    surname: 'Кузнецов',
    mail: 'p.kuznetsov@romashka.local',
    state: 'created',
    person_id: people[0]?.id ?? null,
    error: null,
    requested_by: { subject: 'helpdesk@romashka.local', display_name: 'HelpDesk' },
    requested_at: iso(daysAgo(2.4)),
    decided_at: iso(daysAgo(2.3)),
    decided_by: { subject: ADMIN_PRINCIPAL.subject, display_name: ADMIN_PRINCIPAL.display_name },
    reason: null,
    source_request_id: null,
  },
];

export { ADMIN_PRINCIPAL };
