import { expect, test, type Page, type Route } from '@playwright/test';
import type { Me } from '../src/api';
import { mockBranding } from './branding-fixtures';
import { mockAuth } from './auth-fixtures';

// Негативные ветви списка людей, которые не проверяются живым стендом:
// загрузка, 500, сетевой сбой, недоступные источники и гонка «поздний ответ
// против свежего». Данные синтетические и мокнутые (тот же приём, что в
// mobile-overflow.spec.ts): живой CI-стенд такие ответы не воспроизводит.

const PROFILE = {
  subject: 'e2e-negative',
  display_name: 'E2E Admin',
  role: 'urm-admin',
  permissions: ['people.read', 'people.create', 'sources.manage'],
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
    {
      id: 'p-02',
      display_name: 'E2E Person 02',
      created_at: '2026-01-02T09:30:00Z',
      primary_source_id: SOURCE_ID,
      primary_source_name: 'e2e.people.primary',
      retired_at: null,
    },
  ],
  limit: 20,
  offset: 0,
  total: 2,
};

/** Сырой текст, который может прийти в теле 5xx: он не должен попасть в UI. */
const RAW_SERVER_TEXT = 'relation "person" does not exist at character 15';

/** Обработчик перехватывает нужные пути первым; `true` — ответ уже отдан. */
type ApiHandler = (route: Route, path: string, method: string, url: URL) => Promise<boolean>;

async function installApi(page: Page, handler: ApiHandler): Promise<void> {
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
      const url = new URL(request.url());
      if (await handler(route, url.pathname, request.method(), url)) return;
      let body: unknown = null;
      if (url.pathname === '/api/auth/me') body = PROFILE;
      else if (url.pathname === '/api/people') body = PEOPLE;
      else if (url.pathname === '/api/sources') body = SOURCES;
      else if (/^\/api\/people\/requests\/[^/]+$/.test(url.pathname)) {
        body = { state: 'pending', login: 'e2e-login', source_name: 'e2e.people.primary' };
      } else if (/^\/api\/people\/[^/]+\/grants$/.test(url.pathname)) {
        body = { items: [], limit: 50, offset: 0, total: 0 };
      }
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

test.describe('негативные ветви списка людей', () => {
  test('загрузка видна, пока ответ не пришёл', async ({ page }) => {
    let release!: () => void;
    const hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    await installApi(page, async (route, path) => {
      if (path !== '/api/people') return false;
      await hold;
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(PEOPLE),
      });
      return true;
    });

    await page.goto('/people');
    await expect(page.locator('main [aria-busy="true"]')).toBeVisible();

    release();
    await expect(page.getByRole('link', { name: /E2E Person 01/ })).toBeVisible();
  });

  test('500 показывает локализованное сообщение и не раскрывает текст сервера', async ({
    page,
  }) => {
    await installApi(page, async (route, path) => {
      if (path !== '/api/people') return false;
      await route.fulfill({ status: 500, contentType: 'text/html', body: RAW_SERVER_TEXT });
      return true;
    });

    await page.goto('/people');
    await expect(page.getByRole('alert')).toContainText('Не удалось загрузить данные (HTTP 500)');
    await expect(page.getByText(RAW_SERVER_TEXT)).toHaveCount(0);
  });

  test('сетевой сбой показывает то же сообщение об ошибке', async ({ page }) => {
    await installApi(page, async (route, path) => {
      if (path !== '/api/people') return false;
      await route.abort('connectionfailed');
      return true;
    });

    await page.goto('/people');
    await expect(page.getByRole('alert')).toContainText('Не удалось загрузить данные');
  });

  test('недоступные источники предлагают повтор, и повтор открывает выбор', async ({ page }) => {
    let sourcesRequests = 0;
    await installApi(page, async (route, path) => {
      if (path !== '/api/sources') return false;
      sourcesRequests += 1;
      await route.fulfill(
        sourcesRequests === 1
          ? { status: 500, contentType: 'application/json', body: '{}' }
          : { status: 200, contentType: 'application/json', body: JSON.stringify(SOURCES) },
      );
      return true;
    });

    await page.goto('/people');
    await page.getByRole('button', { name: 'Принять сотрудника' }).click();
    await expect(page.getByRole('dialog').getByRole('alert')).toContainText(
      'Не удалось загрузить данные',
    );

    await page.getByRole('button', { name: 'Повторить', exact: true }).click();
    await expect(page.getByRole('combobox', { name: 'Источник' })).toBeVisible();
  });

  test('поздний ответ не перезаписывает свежий результат фильтра', async ({ page }) => {
    let releaseStale!: () => void;
    const staleHold = new Promise<void>((resolve) => {
      releaseStale = resolve;
    });
    await installApi(page, async (route, _path, _method, url) => {
      if (url.pathname !== '/api/people') return false;
      if ((url.searchParams.get('q') ?? '') === '') {
        // Первая выборка (без фильтра) задерживается до конца теста.
        await staleHold;
        try {
          await route.fulfill({
            status: 200,
            contentType: 'application/json',
            body: JSON.stringify(PEOPLE),
          });
        } catch {
          // Запрос уже отменён браузером: устаревший ответ никуда не попадает.
        }
        return true;
      }
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ items: [PEOPLE.items[1]], limit: 20, offset: 0, total: 1 }),
      });
      return true;
    });

    await page.goto('/people');
    await expect(page.locator('main [aria-busy="true"]')).toBeVisible();

    await page.getByPlaceholder('Имя или фамилия…').fill('Person 02');
    await expect(page.getByRole('link', { name: /E2E Person 02/ })).toBeVisible();
    await expect(page.getByRole('link', { name: /E2E Person 01/ })).toHaveCount(0);

    // Отпускаем устаревшую выборку: на экране обязан остаться свежий результат.
    releaseStale();
    await expect(page.getByRole('link', { name: /E2E Person 02/ })).toBeVisible();
    await expect(page.getByRole('link', { name: /E2E Person 01/ })).toHaveCount(0);
  });
});
