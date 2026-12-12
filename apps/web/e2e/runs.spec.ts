import { expect, test, type TestInfo } from '@playwright/test';
import { readFile } from 'node:fs/promises';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

// Критерий выхода e2e за один проход: раздел «Запуски» показывает прогон,
// засеянный `seed-runs.mjs` для источника `e2e.people.primary`, — тип, имя
// источника (LEFT JOIN на `source`) и состояние. Джоба e2e не поднимает ни
// Temporal, ни воркер, поэтому единственный честный способ доказать путь
// чтения — засеять строку read-модели напрямую. Раздел read-only, поэтому
// тест безопасен под fullyParallel (desktop + narrow).
//
// Сеяная строка одна, поэтому утверждения не зависят от порядка: берём первую
// подходящую строку, а не требуем единственности.

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';

test('запуски: раздел показывает засеянный прогон источника', async ({
  page,
}, testInfo: TestInfo) => {
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');

  await page.goto('/runs');
  await expect(page).toHaveURL(/\/runs$/);
  await expect(page.getByRole('heading', { name: 'Запуски' })).toBeVisible();

  const runLink = page
    .getByRole('link', { name: /Синхронизация источника.*e2e\.people\.primary/ })
    .first();
  await expect(runLink).toBeVisible();
  await expect(runLink).toContainText('успешно');
  await page.screenshot({ path: testInfo.outputPath('runs-list.png'), fullPage: true });

  // Карточка прогона: клик по типу открывает шаги, засеянные seed-runs.mjs.
  await runLink.click();
  await expect(page).toHaveURL(/\/runs\/[^/]+$/);
  await expect(page.getByRole('heading', { name: 'Синхронизация источника' })).toBeVisible();
  await expect(page.getByText('Шаги', { exact: true })).toBeVisible();

  // Холст версии шаблона тоже показывает идентификаторы шагов: берём ленту шагов.
  const loadStep = page
    .getByTestId('run-timeline')
    .getByRole('button', { name: /urm\.load-source/ });
  await expect(loadStep.first()).toContainText('успешно');

  // Детали шага живут в раскрывающейся секции: до клика панель журнала не
  // монтируется, а `detail`/`outputs` не отрисованы. Раскрываем шаг
  // push-snapshot и проверяем настоящие выходы журнала — те, что воркер
  // записывает в `run_step_attempt.outputs` (`accounts: 2, groups: 1,
  // memberships: 1`), а не текстовую сводку в `detail`.
  const snapshotStep = page
    .getByTestId('run-timeline')
    .getByRole('button', { name: /urm\.push-snapshot/ });
  await snapshotStep.first().click();
  // Секция шага адресуется тем же id, что назван в `aria-controls` кнопки.
  const controls = await snapshotStep.first().getAttribute('aria-controls');
  if (controls === null) throw new Error('у раскрытого шага нет aria-controls');
  const snapshotDetail = page.locator(`#${controls}`);
  const technical = snapshotDetail.locator('summary').filter({ hasText: 'Технические сведения' });
  await technical.click();
  // KeyValues рисует пару `<dl><div><dt>ключ</dt><dd>значение</dd></div></dl>`:
  // берём dd именно той строки, чей dt назван ключом, и сверяем значение.
  const outputRow = (label: string) =>
    snapshotDetail.locator('dl > div', { has: page.getByText(label, { exact: true }) });
  await expect(outputRow('accounts').locator('dd')).toBeVisible();
  await expect(outputRow('accounts').locator('dd')).toHaveText('2');
  await expect(outputRow('groups').locator('dd')).toHaveText('1');
  await expect(outputRow('memberships').locator('dd')).toHaveText('1');
  await snapshotStep.first().click();
  await snapshotStep.first().click();
  await expect(outputRow('accounts').locator('dd')).toBeVisible();
  const files = snapshotDetail.getByRole('list', { name: 'Файлы', exact: true });
  await expect(files.getByText('Файл скрыт: обнаружен секрет')).toBeVisible();
  const downloadButton = files.getByRole('button', { name: /Скачать файл «Отчёт_/ });
  await expect(downloadButton).toBeVisible();
  await files.getByText('SHA-256', { exact: true }).focus();
  await page.keyboard.press('Enter');
  await expect(files.locator('code')).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  const downloadEvent = page.waitForEvent('download');
  await downloadButton.click();
  const download = await downloadEvent;
  expect(download.suggestedFilename()).toMatch(/^tool-artifact-[0-9a-f-]+-a1-i1-1\.bin$/);
  const path = await download.path();
  expect(path).not.toBeNull();
  expect(await readFile(path!)).toEqual(Buffer.from([0, 255, 128, 13, 10]));
  await page.screenshot({ path: testInfo.outputPath('run-detail.png'), fullPage: true });
});
