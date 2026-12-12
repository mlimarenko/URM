import { expect, test, type TestInfo } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';
const RETIRED_NAME = 'E2E Person 07';

test('retired person is marked in both views and has an offboarding run', async ({
  page,
}, info: TestInfo) => {
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');
  await page.goto(`/people?q=${encodeURIComponent(RETIRED_NAME)}`);
  await expect(page.getByRole('heading', { name: 'Люди' })).toBeVisible();
  const retired = page.getByRole('link', { name: new RegExp(RETIRED_NAME) });
  await expect(retired.getByText(/уволен/)).toBeVisible();
  await page.screenshot({ path: info.outputPath('offboarding-people-list.png'), fullPage: true });
  await retired.click();
  await expect(page.getByRole('heading', { name: RETIRED_NAME })).toBeVisible();
  await expect(page.getByText('завершён')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Выдать доступ' })).toHaveCount(0);
  await page.screenshot({ path: info.outputPath('offboarding-person-detail.png'), fullPage: true });
  await page.getByRole('link', { name: 'Открыть запуск' }).click();
  await expect(page).toHaveURL(/\/runs\/[^/]+$/);
  const timeline = page.getByTestId('run-timeline');
  await expect(timeline.getByRole('button', { name: /check-access/ })).toBeVisible();
  await expect(timeline.getByRole('button', { name: /disable-mailboxes/ })).toBeVisible();
  await page.screenshot({ path: info.outputPath('offboarding-run-detail.png'), fullPage: true });

  await page.goto('/runs?type=urm.person-offboarding');
  await expect(page.getByRole('heading', { name: 'Запуски' })).toBeVisible();
  await expect(page.getByRole('link', { name: /Офбординг/ }).first()).toContainText('успешно');
});
