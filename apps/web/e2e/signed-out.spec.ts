import { expect, test } from '@playwright/test';

// Посетитель без сессии должен видеть, как войти, а не ошибку. Этот
// сценарий намеренно не входит ни под кем и не использует фикстуру входа:
// именно это состояние и не проверял ни один прежний сценарий — все они
// начинали со входа.

const SIGN_IN_LABEL = 'Войти через SSO';
const PROMPT = 'Войдите, чтобы открыть портал.';

for (const route of ['/', '/people', '/sources', '/settings']) {
  test(`без сессии ${route} предлагает войти, а не сообщает об ошибке`, async ({ page }) => {
    await page.context().clearCookies();
    await page.goto(route);

    const signIn = page.getByRole('link', { name: SIGN_IN_LABEL });
    await expect(signIn.first()).toBeVisible();
    await expect(signIn.first()).toHaveAttribute('href', '/api/auth/login');
    await expect(page.getByText(PROMPT)).toBeVisible();
    // Ни красной ошибки, ни чужой идентичности: пустой список и сбой сервера —
    // разные вещи, и посетитель не должен их путать.
    await expect(page.getByRole('alert')).toHaveCount(0);
    await expect(page.getByRole('menuitem', { name: 'Выйти' })).toHaveCount(0);
  });
}

test('кнопка входа ведёт на провайдера входа', async ({ page }) => {
  await page.context().clearCookies();
  await page.goto('/sources');

  // Переход на Keycloak делает сам браузер по редиректу urm-api, поэтому
  // проверяем сам редирект, а не отрисовку чужой страницы входа.
  const response = await page.request.get('/api/auth/login', { maxRedirects: 0 });
  expect(response.status()).toBe(303);
  const location = response.headers()['location'] ?? '';
  expect(location).toContain('/protocol/openid-connect/auth');
});
