import { expect, test } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

// OIDC-вход через настоящий Keycloak (e2e-only realm `urm`,
// без LDAP — плоский claim `groups` уже проверен на реальной федерации;
// здесь проверяется собственный authorization_code flow urm-api, резолюция
// роли по claim `groups` и сессия). Фикстуру realm/пользователей заводит
// e2e/oidc-fixtures/setup-realm.mjs (шаг джобы `e2e` в .gitlab-ci.yml, не
// часть жизненного цикла Playwright). Строку group_role_mapping не сеет
// никто: её заводит сам api при старте по URM_BOOTSTRAP_ADMIN_GROUP
// (src/bootstrap.rs), поэтому этот тест заодно и есть проверка того
// механизма, которым открывается настоящая установка.

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';
const VIEWER_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_VIEWER_PASSWORD ?? '';
const AMBIGUOUS_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_GUEST_PASSWORD ?? '';

test('член группы urm-admin входит и получает роль urm-admin', async ({ page }) => {
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  // axum's Redirect::to (auth/mod.rs) answers 303 See Other, not 302.
  expect(callback.status()).toBe(303);

  await page.waitForURL('**/');
  const me = await page.request.get('/api/auth/me');
  expect(me.status()).toBe(200);
  const body = (await me.json()) as { subject: string; display_name: string; role: string };
  expect(body.role).toBe('urm-admin');
  expect(body.subject).toBeTruthy();

  // `page.request` above is a bare API call outside the browser's
  // HTTP cache and would have passed even with the defect it closes — a
  // cached pre-login `401` from `/api/auth/me` surviving the callback,
  // which left the header still showing «Войти» after a real sign-in
  // (reproduced in Firefox; Chromium happened not to reuse that cache
  // entry, so this class of regression needs the actual SPA header, not
  // just the callback's own status). `SessionProvider` fetches
  // `/api/auth/me` itself on mount through the page's real `fetch`, so
  // asserting on the rendered header exercises the exact call that must
  // never be answered from a stale cache entry.
  await expect(page.getByRole('link', { name: 'Войти через SSO' })).toHaveCount(0);
  const account = page.getByRole('banner').getByRole('button', { name: body.display_name });
  await expect(account).toBeVisible();
  await account.click();
  await expect(page.getByRole('menuitem', { name: 'Выйти' })).toBeVisible();
});

test('пользователь без строки в group_role_mapping попадает на баннер отказа и без сессии', async ({
  page,
}) => {
  const callback = await signInAtKeycloak(page, 'e2e-viewer', VIEWER_PASSWORD);
  expect(callback.status()).toBe(303);

  await page.waitForURL('**/?auth=denied');
  await expect(page.getByRole('alert')).toBeVisible();

  const me = await page.request.get('/api/auth/me');
  expect(me.status()).toBe(401);
});

test('две разные custom роли отказывают в OIDC callback без выдачи сессии', async ({ page }) => {
  const callback = await signInAtKeycloak(page, 'e2e-ambiguous', AMBIGUOUS_PASSWORD);
  expect(callback.status()).toBe(303);
  expect(callback.headers().location).toBe('/?auth=denied');

  await page.waitForURL('**/?auth=denied');
  await expect(page.getByRole('alert')).toBeVisible();
  await expect(page.getByRole('menuitem', { name: 'Выйти' })).toHaveCount(0);
  await expect(page.getByRole('main').getByRole('link', { name: 'Войти через SSO' })).toBeVisible();

  const me = await page.request.get('/api/auth/me');
  expect(me.status()).toBe(401);
});
