import { randomUUID } from 'node:crypto';
import pg from 'pg';
import { expect, test } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

// Seeds only the read model after a real OIDC login. No worker or notification delivery is claimed.
test('own inbox preserves literal text, marks it read and excludes another principal', async ({
  page,
  browser,
}, info) => {
  const response = await signInAtKeycloak(
    page,
    'e2e-admin',
    process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '',
  );
  expect(response.status()).toBe(303);
  await page.waitForURL('**/');
  const profile = (await (await page.request.get('/api/auth/me')).json()) as {
    subject: string;
    permissions: string[];
  };
  expect(profile.permissions).toContain('notifications.read');
  const client = new pg.Client({ connectionString: process.env.URM_API_DATABASE_URL });
  const id = randomUUID();
  const subject = `Уведомление стенда ${id}`;
  const body = '<strong>Буквальный текст, не HTML</strong>';
  await client.connect();
  try {
    const inserted = await client.query(
      `insert into process_notification (id, run_id, rule_id, event, principal_id, subject, body)
       select $1, r.id, $2, 'run.succeeded', p.id, $3, $4
       from run r cross join principal p
       where r.temporal_run_id = 'e2e-runs-seed-1' and p.subject = $5`,
      [id, `fixture-${id}`, subject, body, profile.subject],
    );
    expect(inserted.rowCount).toBe(1);
    await page.goto('/notifications');
    await expect(page.getByRole('heading', { name: 'Уведомления', exact: true })).toBeVisible();
    const card = page
      .getByRole('article')
      .filter({ has: page.getByRole('heading', { name: subject }) });
    await expect(card.getByText(body, { exact: true })).toBeVisible();
    await expect(card.locator('strong')).toHaveCount(0);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(
      true,
    );
    await page.screenshot({ path: info.outputPath('notification-unread.png'), fullPage: true });
    const read = page.waitForResponse(
      (item) =>
        item.request().method() === 'POST' &&
        new URL(item.url()).pathname === `/api/notifications/${id}/read`,
    );
    await card.getByRole('button', { name: 'Отметить прочитанным' }).click();
    expect((await read).status()).toBe(200);
    await expect(card.getByText('Прочитано', { exact: true })).toBeVisible();
    await page.reload();
    await expect(card.getByText('Прочитано', { exact: true })).toBeVisible();
    await page.getByRole('checkbox', { name: 'Только непрочитанные' }).check();
    await expect(page.getByRole('heading', { name: subject })).toHaveCount(0);

    const other = await browser.newContext({ baseURL: process.env.E2E_BASE_URL, locale: 'ru-RU' });
    try {
      const viewer = await other.newPage();
      const callback = await signInAtKeycloak(
        viewer,
        'e2e-inbox-reader',
        process.env.HARNESS_KEYCLOAK_E2E_VIEWER_PASSWORD ?? '',
      );
      expect(callback.status()).toBe(303);
      await viewer.waitForURL('**/');
      const inbox = await viewer.request.get('/api/notifications');
      expect(inbox.status()).toBe(200);
      expect((await inbox.json()).items.some((item: { id: string }) => item.id === id)).toBe(false);
      expect((await viewer.request.post(`/api/notifications/${id}/read`)).status()).toBe(404);
    } finally {
      await other.close();
    }
  } finally {
    await client.query('delete from process_notification where id = $1', [id]);
    await client.end();
  }
});
