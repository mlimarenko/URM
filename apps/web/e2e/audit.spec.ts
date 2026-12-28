import { expect, test, type TestInfo } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import { mockBranding } from './branding-fixtures';

test('audit columns resize by the requested distance and retain their width', async ({ page }) => {
  await mockBranding(page);
  await page.route('**/api/auth/me', (route) =>
    route.fulfill({
      json: {
        subject: 'reader',
        display_name: 'Reader',
        role: 'urm-auditor',
        permissions: ['audit.read'],
      },
    }),
  );
  const id = crypto.randomUUID();
  await page.route('**/api/audit/events?*', (route) =>
    route.fulfill({
      json: {
        items: [
          {
            id,
            action: 'auth.evidence',
            target: `${id}:revision=12:group_count=21:outcome=granted`,
            actor: null,
            occurred_at: '2026-12-28T08:38:00Z',
          },
        ],
        total: 1,
      },
    }),
  );
  await page.goto('/audit');
  const table = page.locator('[data-table="audit"]');
  await expect(table.getByText('Вход разрешён · Групп: 21')).toBeVisible();
  await expect(table).not.toContainText(id);
  const header = table.getByRole('columnheader', { name: 'Событие' });
  const handle = header.getByRole('separator');
  const width = () => header.evaluate((element) => element.offsetWidth);
  const before = await width();
  const adjacent = table.getByRole('columnheader', { name: 'Объект' });
  const adjacentWidth = () => adjacent.evaluate((element) => element.offsetWidth);
  const originalAdjacent = await adjacentWidth();
  await handle.press('ArrowRight');
  await expect.poll(width).toBe(before + 10);
  await page.reload();
  await expect.poll(adjacentWidth).toBe(originalAdjacent);
  await expect.poll(width).toBe(before + 10);
  await handle.press('ArrowLeft');
  await expect.poll(width).toBe(before);
  await handle.press('Home');
  await expect.poll(width).toBe(before);
});

// Критерии выхода e2e за один проход: вход в систему пишет
// audit_event с action='auth.login' (auth/mod.rs callback), и раздел
// «Аудит» показывает её на первой странице (order by occurred_at desc) —
// поэтому раздел не требует специального сида: сам факт входа в этом же
// тесте даёт строку для проверки. Фильтр по точному action='auth.login'
// (сервер матчит точно, а не подстрокой) оставляет только события входа.
// Раздел read-only: тест ничего не мутирует, поэтому полностью безопасен
// под fullyParallel (desktop + narrow). Событие входа проверяется и на
// границе API (`GET /api/audit/events`), не только в таблице SPA.

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';

test('аудит: событие входа видно в журнале, фильтр по action показывает строки', async ({
  page,
}, testInfo: TestInfo) => {
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');

  await page.goto('/audit');
  await expect(page).toHaveURL(/\/audit$/);
  await expect(page.getByRole('heading', { name: 'Журнал аудита' })).toBeVisible();

  // Новейшее событие — вход, только что совершённый этим же тестом. Роу
  // с action='auth.login' может быть не одна (каждый входивший тест
  // оставляет свою, в том числе параллельно), поэтому проверяем наличие
  // строки именно этого администратора, а не то, что она первая по времени.
  await expect(page.getByText('Вход в URM', { exact: true }).first()).toBeVisible();
  await expect(
    page.getByRole('main').getByText('e2e-admin', { exact: true }).first(),
  ).toBeVisible();
  await page.screenshot({ path: testInfo.outputPath('audit-list.png'), fullPage: true });

  // Фильтр по точному action показывает события входа; строка e2e-admin
  // обязана остаться среди них и не обязана быть первой — параллельные
  // тесты входят одновременно.
  await page.getByRole('button', { name: 'Фильтр: Событие' }).click();
  await page.getByRole('checkbox', { name: 'Вход в URM' }).check();
  await page.getByRole('button', { name: 'Применить' }).click();
  await expect(page).toHaveURL(
    (url) => url.searchParams.get('filters')?.includes('auth.login') === true,
  );

  await expect(page.getByText('Вход в URM', { exact: true }).first()).toBeVisible();
  await expect(
    page.getByRole('main').getByText('e2e-admin', { exact: true }).first(),
  ).toBeVisible();

  // Граница API, а не только таблица SPA: тот же журнал читается напрямую по
  // HTTP. Вход обязан оставить событие `auth.login`, видимое через
  // `GET /api/audit/events`; `page.request` несёт сессионную cookie этого же
  // браузерного контекста. Фильтр по точному `action=auth.login` (без
  // `actor`, который матчит `principal.subject` — OIDC `sub`, а не логин),
  // поэтому строку администратора ищем по `actor.display_name`.
  const auditApi = await page.request.get('/api/audit/events?action=auth.login');
  expect(auditApi.status()).toBe(200);
  const auditBody = (await auditApi.json()) as {
    total: number;
    items: Array<{ action: string; actor: { display_name: string } | null }>;
  };
  expect(auditBody.total).toBeGreaterThan(0);
  expect(
    auditBody.items.some(
      (item) => item.action === 'auth.login' && item.actor?.display_name === 'e2e-admin',
    ),
  ).toBe(true);

  const exportButton = page.getByRole('button', { name: 'Экспорт', exact: true });
  for (const format of ['csv', 'json']) {
    await exportButton.focus();
    await page.keyboard.press('Enter');
    const downloadPromise = page.waitForEvent('download');
    await page.getByRole('menuitem', { name: format.toUpperCase(), exact: true }).press('Enter');
    const download = await downloadPromise;
    expect(download.suggestedFilename()).toBe(`urm-audit.${format}`);
    expect(await download.failure()).toBeNull();
    await expect(exportButton).toHaveAttribute('aria-busy', 'false');
    await expect(exportButton).toBeFocused();
  }
});
