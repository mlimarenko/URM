import { expect, test, type Page, type TestInfo } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';
const PROVIDER_KIND = 'e2e.sources.generic';
const uniqueName = (info: TestInfo) =>
  `e2e-source-${info.project.name}-${info.workerIndex}-${info.retry}-${Date.now()}`;
const sourceRow = (page: Page, name: string) =>
  page.getByText(name, { exact: true }).locator('xpath=../..');

async function confirmDelete(page: Page, word: string, label: string) {
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('textbox', { name: new RegExp('Введите') }).fill(word);
  await dialog.getByRole('button', { name: label }).click();
}

test('provider schema and secret references survive create, update and reload', async ({
  page,
}, info) => {
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');
  const sourceName = uniqueName(info);
  const secretName = `${sourceName}-credential`;
  const secretValue = '  e2e secret preserves whitespace  ';

  await page.goto('/secrets');
  await page.getByRole('button', { name: 'Добавить секрет' }).click();
  const secretDialog = page.getByRole('dialog');
  await secretDialog.getByRole('textbox', { name: 'Имя' }).fill(secretName);
  await secretDialog.getByLabel('Значение').fill(secretValue);
  const secretResponse = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' && new URL(response.url()).pathname === '/api/secrets',
  );
  await secretDialog.getByRole('button', { name: 'Сохранить' }).click();
  expect((await secretResponse).status()).toBe(201);
  await expect(page.getByText(secretName, { exact: true })).toBeVisible();
  await expect(page.getByText(secretValue)).toHaveCount(0);

  await page.goto('/sources');
  await page.getByRole('button', { name: 'Добавить источник' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('textbox', { name: 'Название' }).fill(sourceName);
  await dialog.getByRole('radio', { name: /Тестовое подключение/ }).check();
  await dialog
    .getByRole('textbox', { name: 'E2E endpoint' })
    .fill('https://source.example.test/api');
  await dialog.getByRole('combobox', { name: 'E2E mode' }).click();
  await page.getByRole('option', { name: 'read' }).click();
  const labels = dialog
    .locator('fieldset')
    .filter({ has: page.locator('legend', { hasText: 'E2E labels' }) });
  await labels.getByRole('button', { name: 'Добавить строку' }).click();
  await labels.getByRole('textbox', { name: 'E2E labels 1', exact: true }).fill('engineering');
  await labels.getByRole('button', { name: 'Добавить строку' }).click();
  await labels.getByRole('textbox', { name: 'E2E labels 2', exact: true }).fill('production');
  await dialog.getByRole('spinbutton', { name: 'E2E retry count' }).fill('3');
  await dialog.getByRole('textbox', { name: 'E2E optional note' }).fill('created by browser e2e');
  await dialog.getByRole('combobox', { name: 'E2E credential' }).click();
  await page.getByRole('option', { name: secretName }).click();
  const createResponse = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' && new URL(response.url()).pathname === '/api/sources',
  );
  await dialog.getByRole('button', { name: 'Добавить источник' }).click();
  const created = await createResponse;
  expect(created.status()).toBe(201);
  expect((await created.json()).kind).toBe(PROVIDER_KIND);
  await expect(sourceRow(page, sourceName)).toBeVisible();
  await expect(sourceRow(page, sourceName)).toContainText('Тестовое подключение');

  await page.reload();
  await expect(sourceRow(page, sourceName)).toBeVisible();
  await sourceRow(page, sourceName).getByRole('button', { name: 'Настроить' }).click();
  const editing = page.getByRole('dialog');
  await expect(editing.getByRole('textbox', { name: 'Название' })).toHaveValue(sourceName);
  await expect(editing.getByRole('textbox', { name: 'E2E endpoint' })).toHaveValue(
    'https://source.example.test/api',
  );
  await expect(editing.getByRole('textbox', { name: 'E2E labels 1', exact: true })).toHaveValue(
    'engineering',
  );
  await expect(editing.getByRole('textbox', { name: 'E2E labels 2', exact: true })).toHaveValue(
    'production',
  );
  await expect(editing.getByRole('spinbutton', { name: 'E2E retry count' })).toHaveValue('3');
  await expect(editing.getByRole('combobox', { name: 'E2E credential' })).toContainText(secretName);
  await editing
    .getByRole('textbox', { name: 'E2E endpoint' })
    .fill('https://source.example.test/v2');
  const updateResponse = page.waitForResponse(
    (response) =>
      response.request().method() === 'PUT' &&
      new URL(response.url()).pathname === `/api/sources/${encodeURIComponent(sourceName)}`,
  );
  await editing.getByRole('button', { name: 'Сохранить' }).click();
  expect((await updateResponse).status()).toBe(200);
  await page.reload();
  await sourceRow(page, sourceName).getByRole('button', { name: 'Настроить' }).click();
  await expect(page.getByRole('dialog').getByRole('textbox', { name: 'E2E endpoint' })).toHaveValue(
    'https://source.example.test/v2',
  );
  await page.getByRole('dialog').getByRole('button', { name: 'Отмена' }).click();

  await sourceRow(page, sourceName)
    .getByRole('button', { name: `Действия: ${sourceName}` })
    .click();
  await page.getByRole('menuitem', { name: 'Удалить' }).click();
  await confirmDelete(page, sourceName, 'Удалить источник');
  await expect(page.getByText(sourceName, { exact: true })).toHaveCount(0);
  await page.reload();
  await expect(page.getByText(sourceName, { exact: true })).toHaveCount(0);

  await page.goto('/secrets');
  await page.getByRole('button', { name: `Действия: ${secretName}` }).click();
  await page.getByRole('menuitem', { name: 'Удалить' }).click();
  await confirmDelete(page, 'удалить', 'Удалить секрет');
  await expect(page.getByText(secretName, { exact: true })).toHaveCount(0);
});
