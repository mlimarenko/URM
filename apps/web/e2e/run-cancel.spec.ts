import { expect, test, type TestInfo } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import { resetCancelRun } from './oidc-fixtures/run-cancel-fixture.mjs';

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';

test('a running workflow records a cancellation request but does not claim completion', async ({
  page,
}, info: TestInfo) => {
  const workflowType = `e2e.cancel.${info.project.name}`;
  await resetCancelRun(info.project.name);
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');
  await page.goto(`/runs?type=${encodeURIComponent(workflowType)}`);
  await expect(page.getByRole('heading', { name: 'Запуски' })).toBeVisible();
  await page
    .getByRole('link', { name: new RegExp(workflowType.replace(/\./g, '\\.')) })
    .first()
    .click();
  await expect(page).toHaveURL(/\/runs\/[^/]+$/);
  await page.getByRole('button', { name: /^Действия:/ }).click();
  await page.getByRole('menuitem', { name: 'Отменить', exact: true }).click();
  const confirmation = page.getByRole('dialog');
  await expect(confirmation.getByRole('button', { name: 'Запросить отмену' })).toBeDisabled();
  await confirmation.getByRole('textbox', { name: /Введите «отменить»/ }).fill('отменить');
  const cancelResponse = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      /\/api\/runs\/[^/]+\/cancel$/.test(new URL(response.url()).pathname),
  );
  await confirmation.getByRole('button', { name: 'Запросить отмену' }).click();
  expect((await cancelResponse).status()).toBe(200);
  await expect(page.getByText(/Отмена запрошена .*Temporal останавливает/)).toBeVisible();
  await expect(page.getByRole('button', { name: /^Действия:/ })).toHaveCount(0);
  await expect(page.getByText('выполняется', { exact: true }).first()).toBeVisible();
  await page.screenshot({ path: info.outputPath('run-cancel.png'), fullPage: true });
});
