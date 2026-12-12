import { expect, test, type TestInfo } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

// Four seeded grants for one pair must be one current entry, with conflicts
// visible and the per-grant history retained. No worker runs in this CI fixture.

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';

test('access problems stay in reports while preserving current entries and history', async ({
  page,
}, info: TestInfo) => {
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');
  await page.goto('/reports?report=access&view=all&q=E2E%20Person%2015');
  const rows = page.locator('[data-entity-id]').filter({ hasText: 'E2E Person 15' });
  await expect(rows).toHaveCount(1);
  await expect(rows.getByText(/Несколько назначений URM: 2/)).toBeVisible();
  await page.screenshot({
    path: info.outputPath(`access-conflict-${info.project.name}.png`),
    fullPage: true,
  });
  await page.getByRole('combobox', { name: 'Режим списка' }).click();
  await page.getByRole('option', { name: 'История', exact: true }).click();
  await expect(rows).toHaveCount(3);
  await page.getByRole('button', { name: 'Неактивные учётные записи', exact: true }).click();
  await expect(page.getByRole('region', { name: 'Неактивные учётные записи' })).toBeVisible();
  await expect(page.getByRole('link', { name: 'Доступы', exact: true })).toHaveCount(0);
});
