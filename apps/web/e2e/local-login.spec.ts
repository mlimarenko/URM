import { test, expect } from '@playwright/test';

const username = process.env.HARNESS_LOCAL_ADMIN_USERNAME;
const password = process.env.HARNESS_LOCAL_ADMIN_PASSWORD;

// This is a real API/session scenario. No auth routes or cookies are substituted.
test.describe('Локальный вход', () => {
  // Both cases use the same real peer and administrator; no fixture bypass of
  // the login limiter or bounded password worker is permitted.
  test.describe.configure({ mode: 'serial' });
  test.skip(!username || !password, 'Requires an isolated API with configured local administrator');

  for (const viewport of [
    { width: 1440, height: 900 },
    { width: 390, height: 844 },
  ]) {
    test(`пароль, сессия, RBAC и logout ${viewport.width}px`, async ({ page }, testInfo) => {
      await page.setViewportSize(viewport);
      await page.goto('/');
      await expect(page.getByRole('heading', { name: 'URM — управление доступами' })).toBeVisible();
      const methods = await page.request.get('/api/auth/methods');
      expect(methods.status()).toBe(200);
      const availability = (await methods.json()) as { oidc: boolean; local: boolean };
      expect(availability.local).toBe(true);
      if (availability.oidc)
        await expect(page.getByRole('link', { name: 'Войти через SSO' })).toBeVisible();
      else await expect(page.getByRole('link', { name: 'Войти через SSO' })).toHaveCount(0);
      await expect(page.getByLabel('Имя пользователя')).toBeVisible();
      await page.screenshot({
        path: testInfo.outputPath(`local-login-${viewport.width}-light.png`),
      });
      if (viewport.width === 390) {
        await page.evaluate(() => localStorage.setItem('urm.theme', 'dark'));
        await page.reload();
        await expect(page.getByLabel('Имя пользователя')).toBeVisible();
        await page.screenshot({ path: testInfo.outputPath('local-login-390-dark.png') });
        await page.evaluate(() => localStorage.setItem('urm.theme', 'light'));
        await page.reload();
        await expect(page.getByLabel('Имя пользователя')).toBeVisible();
      }

      await page.getByLabel('Имя пользователя').fill(username!);
      await page.getByLabel('Пароль', { exact: true }).fill('synthetic-invalid-local-password');
      await page.getByRole('button', { name: 'Войти', exact: true }).click();
      await expect(page.getByRole('alert')).toHaveText('Неверное имя пользователя или пароль.');
      await expect(page.getByLabel('Пароль', { exact: true })).toHaveValue('');
      await page
        .getByRole('alert')
        .screenshot({ path: testInfo.outputPath('local-login-invalid.png') });
      expect((await page.request.get('/api/auth/me')).status()).toBe(401);

      await page.getByLabel('Пароль', { exact: true }).fill(password!);
      await page.getByRole('button', { name: 'Войти', exact: true }).click();
      await expect(page.getByLabel('Имя пользователя')).toHaveCount(0);
      await expect(page.getByRole('main')).toBeVisible();
      const profile = await page.request.get('/api/auth/me');
      expect(profile.status()).toBe(200);
      const me = (await profile.json()) as { subject: string; role: string; permissions: string[] };
      expect(me.subject).toBe(username);
      expect(me.role).toBe('urm-admin');
      expect(me.permissions).toContain('settings.manage');
      expect((await page.request.get('/api/settings/roles')).status()).toBe(200);
      await page.reload();
      expect((await page.request.get('/api/auth/me')).status()).toBe(200);

      // Logout uses the same public CSRF/session contract as the portal client.
      const challenge = await page.request.get('/api/auth/csrf');
      expect(challenge.status()).toBe(200);
      expect(
        (await page.request.post('/api/auth/logout', { data: await challenge.json() })).status(),
      ).toBe(204);
      expect((await page.request.get('/api/auth/me')).status()).toBe(401);
      await page.reload();
      await expect(page.getByLabel('Имя пользователя')).toBeVisible();
      await expect(page.getByLabel('Пароль', { exact: true })).toHaveValue('');
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(
        true,
      );
    });
  }
});
