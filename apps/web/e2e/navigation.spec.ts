import { expect, test, type Page } from '@playwright/test';
import type { Me } from '../src/api';
import { mockBranding } from './branding-fixtures';
import { mockAuth } from './auth-fixtures';

// Ветви браузерной истории и повторной отправки: Back/Forward/reload не должны
// терять экран или состояние сессии, а форма создания не должна отправлять
// вторую заявку, пока первая в полёте. Данные синтетические и мокнутые (тот же
// приём, что в mobile-overflow.spec.ts): предмет здесь — поведение интерфейса,
// реальный OIDC/API-стек проверяют спеки с живым стендом.

const PROFILE = {
  subject: 'e2e-navigation',
  display_name: 'E2E Admin',
  role: 'urm-admin',
  permissions: ['people.read', 'people.create', 'sources.manage', 'access.read', 'access.manage'],
} satisfies Me;

const SOURCE_ID = '11111111-1111-1111-1111-111111111111';

const SOURCES = [
  {
    id: SOURCE_ID,
    name: 'e2e.people.primary',
    kind: 'ldap',
    config: {},
    can_create_person: true,
    created_at: '2026-01-01T09:00:00Z',
    updated_at: '2026-01-02T09:00:00Z',
    sync_requested_at: null,
  },
];

const PEOPLE = {
  items: [
    {
      id: 'p-01',
      display_name: 'E2E Person 01',
      created_at: '2026-01-01T09:00:00Z',
      primary_source_id: SOURCE_ID,
      primary_source_name: 'e2e.people.primary',
      retired_at: null,
    },
  ],
  limit: 20,
  offset: 0,
  total: 1,
};

const PERSON = {
  id: 'p-01',
  display_name: 'E2E Person 01',
  created_at: '2026-01-01T09:00:00Z',
  primary_source_id: SOURCE_ID,
  primary_source_name: 'e2e.people.primary',
  retirement: null,
  mailboxes: [],
  accounts: [
    {
      id: 'a-01',
      source_id: SOURCE_ID,
      source_name: 'e2e.people.primary',
      external_id: 'uid=e2e-person-01,ou=people,dc=example,dc=test',
      attributes: { distinguishedName: 'uid=e2e-person-01,ou=people,dc=example,dc=test' },
      capabilities: { reset_password: true, disable: true },
      management_available: true,
      absent_since: null,
      groups: [{ id: 'g-01', external_id: 'e2e-people-admins' }],
    },
  ],
};

const EMPTY_PAGE = { items: [], limit: 50, offset: 0, total: 0 };

interface MockOptions {
  /** Сколько POST-заявок на создание дошло до сервера. */
  posts?: { count: number };
  /** Задерживает ответ POST, пока не разрешат: ловит гонку повторной отправки. */
  holdCreatePost?: () => Promise<void>;
}

/** Синтетический backend: матчер по pathname, как в mobile-overflow.spec.ts. */
async function mockPeopleApi(page: Page, options: MockOptions = {}): Promise<void> {
  await page.route(
    (url) => url.pathname === '/version',
    (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: '{"name":"urm","version":"test","revision":"test","built_at":"2026-01-01T00:00:00Z"}',
      }),
  );
  await page.route(
    (url) => url.pathname.startsWith('/api/'),
    async (route) => {
      const request = route.request();
      const path = new URL(request.url()).pathname;
      if (path === '/api/people' && request.method() === 'POST') {
        if (options.posts !== undefined) options.posts.count += 1;
        await options.holdCreatePost?.();
        await route.fulfill({
          status: 202,
          contentType: 'application/json',
          body: JSON.stringify({
            id: 'req-1',
            login: 'e2e-login',
            source_name: 'e2e.people.primary',
            state: 'pending',
          }),
        });
        return;
      }
      let body: unknown = null;
      if (path === '/api/auth/me') body = PROFILE;
      else if (path === '/api/people') body = PEOPLE;
      else if (path === '/api/sources') body = SOURCES;
      else if (path === '/api/access') body = { ...EMPTY_PAGE, sources: [] };
      else if (/^\/api\/people\/requests\/[^/]+$/.test(path)) {
        body = { state: 'pending', login: 'e2e-login', source_name: 'e2e.people.primary' };
      } else if (/^\/api\/people\/[^/]+\/grants$/.test(path)) body = EMPTY_PAGE;
      else if (/^\/api\/people\/[^/]+$/.test(path)) body = PERSON;
      if (body === null) {
        await route.fulfill({ status: 404, contentType: 'application/json', body: '{}' });
        return;
      }
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(body),
      });
    },
  );
  await mockBranding(page);
  await mockAuth(page);
}

test.describe('история браузера', () => {
  test.beforeEach(async ({ page }) => {
    await mockPeopleApi(page);
  });

  test('Back и Forward возвращают список и карточку', async ({ page }) => {
    await page.goto('/people');
    await expect(page.getByRole('heading', { name: 'Люди', level: 1 })).toBeVisible();

    await page.getByRole('link', { name: /E2E Person 01/ }).click();
    await expect(page.getByRole('heading', { name: 'E2E Person 01' })).toBeVisible();
    await expect(page).toHaveURL(/\/people\/p-01$/);

    await page.goBack();
    await expect(page.getByRole('heading', { name: 'Люди', level: 1 })).toBeVisible();
    await expect(page.getByRole('link', { name: /E2E Person 01/ })).toBeVisible();
    await expect(page).toHaveURL(/\/people$/);

    await page.goForward();
    await expect(page.getByRole('heading', { name: 'E2E Person 01' })).toBeVisible();
    await expect(page).toHaveURL(/\/people\/p-01$/);
  });

  test('перезагрузка глубокой ссылки восстанавливает карточку', async ({ page }) => {
    await page.goto('/people/p-01');
    await expect(page.getByRole('heading', { name: 'E2E Person 01' })).toBeVisible();

    await page.reload();

    await expect(page.getByRole('heading', { name: 'E2E Person 01' })).toBeVisible();
    await page.getByRole('heading', { name: 'Учётные записи', exact: true }).click();
    await expect(page.getByText('e2e.people.primary', { exact: true }).first()).toBeVisible();
    await expect(page.getByRole('navigation', { name: 'Страницы списка' })).toHaveCount(0);
  });
});

test.describe('повторная отправка', () => {
  test('вторая отправка не уходит, пока первая заявка в полёте', async ({ page }) => {
    const posts = { count: 0 };
    let release!: () => void;
    const hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    await mockPeopleApi(page, { posts, holdCreatePost: () => hold });

    await page.goto('/people');
    await page.getByRole('button', { name: 'Принять сотрудника' }).click();
    await page.getByRole('combobox', { name: 'Источник' }).click();
    await page.getByRole('option', { name: /e2e.people.primary/ }).click();
    const dialog = page.getByRole('dialog');
    await dialog.getByLabel('Логин', { exact: true }).fill('e2e-login');
    await dialog.getByLabel('Имя', { exact: true }).fill('E2E');
    await dialog.getByLabel('Фамилия', { exact: true }).fill('Person');
    await dialog.getByLabel('Почта', { exact: true }).fill('e2e-login@example.org');

    await page.getByRole('button', { name: 'Создать', exact: true }).click();
    await expect.poll(() => posts.count).toBe(1);
    const submitting = page.getByRole('button', { name: 'Создаём…' });
    await expect(submitting).toBeDisabled();

    // Программный клик по отключённой кнопке — попытка обойти блокировку UI:
    // вторая заявка всё равно не должна уйти на сервер.
    await submitting.evaluate((button) => (button as HTMLButtonElement).click());
    expect(posts.count).toBe(1);

    release();
    await expect(page.getByText('Заявка принята, ждём подтверждения от источника…')).toBeVisible();
    expect(posts.count).toBe(1);
  });
});
