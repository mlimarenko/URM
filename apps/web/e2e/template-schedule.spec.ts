import { expect, test, type TestInfo } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';
const TEMPLATE_NAME = 'e2e-template-run';
const SCHEDULE_PATH = `/api/templates/${TEMPLATE_NAME}/schedules`;
const CADENCE_BY_PROJECT: Record<string, { seconds: number; label: string }> = {
  desktop: { seconds: 3600, label: 'каждый час' },
  narrow: { seconds: 21600, label: 'каждые 6 часов' },
};

test('schedule has its own create, disable and delete lifecycle', async ({
  page,
}, info: TestInfo) => {
  const cadence = CADENCE_BY_PROJECT[info.project.name] ?? { seconds: 3600, label: 'каждый час' };
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');
  await page.goto(`/processes/${TEMPLATE_NAME}`);
  await expect(page.getByRole('heading', { name: TEMPLATE_NAME })).toBeVisible();
  const schedules = page.locator('summary').filter({ hasText: 'Расписания' });
  await expect(schedules).toBeVisible();
  await expect(schedules.locator('..')).not.toHaveAttribute('open', '');
  await schedules.click();
  await page.getByRole('combobox', { name: 'Период' }).click();
  await page.getByRole('option', { name: cadence.label }).click();
  const created = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' && new URL(response.url()).pathname === SCHEDULE_PATH,
  );
  await page.getByRole('button', { name: 'Добавить расписание' }).click();
  const form = page.getByRole('dialog');
  await expect(form.getByText('Переменные не требуются.')).toBeVisible();
  await form.getByRole('button', { name: 'Добавить расписание' }).click();
  const confirmation = page.getByRole('dialog', { name: 'Включить повторяющийся запуск?' });
  await confirmation.getByRole('textbox', { name: /Введите «запустить»/ }).fill('запустить');
  await confirmation.getByRole('button', { name: 'Добавить расписание' }).click();
  const createResponse = await created;
  expect(createResponse.status()).toBe(201);
  const schedule = (await createResponse.json()) as {
    id: string;
    every_seconds: number;
    enabled: boolean;
  };
  expect(schedule.every_seconds).toBe(cadence.seconds);
  expect(schedule.enabled).toBe(true);
  const row = page.locator(`[data-entity-id="${schedule.id}"]`);
  await expect(row).toContainText(cadence.label);
  await expect(row.getByText('включено')).toBeVisible();
  await page.screenshot({ path: info.outputPath('schedule-created.png'), fullPage: true });

  const itemPath = `${SCHEDULE_PATH}/${schedule.id}`;
  const disabled = page.waitForResponse(
    (response) =>
      response.request().method() === 'PATCH' && new URL(response.url()).pathname === itemPath,
  );
  await row.getByRole('button', { name: 'Выключить' }).click();
  expect((await disabled).status()).toBe(200);
  await expect(row.getByText('выключено')).toBeVisible();
  await expect(row.getByRole('button', { name: 'Включить' })).toBeVisible();
  await page.screenshot({ path: info.outputPath('schedule-disabled.png'), fullPage: true });

  const deleted = page.waitForResponse(
    (response) =>
      response.request().method() === 'DELETE' && new URL(response.url()).pathname === itemPath,
  );
  await row.getByRole('button', { name: 'Удалить' }).click();
  expect((await deleted).status()).toBe(204);
  await expect(row).toHaveCount(0);
});
