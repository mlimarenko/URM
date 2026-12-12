import { expect, test } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';
const SYNC_SOURCE = 'e2e-sync-source';

// В e2e-контуре нет Temporal: воркер не заберёт заявку, поэтому проверяются
// только сам запрос и появившееся ожидающее состояние, а не выполненная
// синхронизация. Проекты desktop и narrow идут параллельно против одной базы,
// а заявку снимать некому, поэтому клик и проверка состояния терпимы к тому,
// что заявку уже оставил соседний проект: принятый ответ — 202 или 409.
test('источники: «синхронизировать сейчас» фиксируется как ожидающая заявка', async ({ page }) => {
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');

  await page.goto('/sources');

  const row = page.locator(`[data-entity-id="${SYNC_SOURCE}"]`);
  await expect(row).toBeVisible();

  await row.getByRole('button', { name: `Действия: ${SYNC_SOURCE}` }).click();
  const sync = page.getByRole('menuitem', { name: 'Синхронизировать' });
  if (await sync.count()) {
    const syncResponse = page.waitForResponse(
      (response) =>
        response.request().method() === 'POST' &&
        new URL(response.url()).pathname === `/api/sources/${SYNC_SOURCE}/sync`,
    );
    await sync.click();
    expect([202, 409]).toContain((await syncResponse).status());
  }

  // Заявку хранит API, а не состояние страницы: перезагрузка её сохраняет.
  await page.reload();
  const pendingRow = page.locator(`[data-entity-id="${SYNC_SOURCE}"]`);
  await expect(pendingRow.getByText(/синхронизация запрошена/)).toBeVisible();
  await expect(pendingRow.getByText('В очереди', { exact: true })).toBeVisible();
  await pendingRow.getByRole('button', { name: `Действия: ${SYNC_SOURCE}` }).click();
  await expect(page.getByRole('menuitem', { name: 'В очереди' })).toBeDisabled();
});
