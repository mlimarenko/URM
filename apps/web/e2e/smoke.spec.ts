import { expect, test } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

// Минимальный smoke против настоящих контейнеров — не JSDOM/моков.
// Что входит и почему исключено остальное (ldapsearch каталогов) — описано в
// границах этой истории.

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';

test('api /readyz отвечает готовностью с настоящим Postgres', async ({ request }) => {
  const response = await request.get('/readyz');
  expect(response.status()).toBe(200);
  const body = (await response.json()) as { status: string };
  expect(body.status).toBe('ok');
});

test('SPA отдаётся из api-контейнера и видит живой api', async ({ page }) => {
  // Без сессии оболочка обязана отрисоваться и позвать войти, а сам
  // «Обзор» с проверкой связи закрыт правом, поэтому дальше входим.
  await page.context().clearCookies();
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'URM — управление доступами' })).toBeVisible();
  await expect(page.getByRole('link', { name: 'Войти через SSO' })).toBeVisible();

  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');

  await expect(page.getByRole('heading', { name: 'Оперативный обзор' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Последние запуски' })).toBeVisible();
});
