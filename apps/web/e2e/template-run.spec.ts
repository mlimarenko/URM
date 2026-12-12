import { expect, test, type TestInfo } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';
const TEMPLATE_NAME = 'e2e-template-run';

test('dry run is queued without a fabricated plan; real run needs typed confirmation', async ({
  page,
}, info: TestInfo) => {
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');
  await page.goto(`/processes/${TEMPLATE_NAME}`);
  await expect(page.getByRole('heading', { name: TEMPLATE_NAME })).toBeVisible();
  await page.getByRole('button', { name: 'Запустить', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByText('Переменные не требуются.')).toBeVisible();
  const dryResponse = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      new URL(response.url()).pathname === `/api/templates/${TEMPLATE_NAME}/dry-run`,
  );
  await dialog.getByRole('button', { name: 'Проверить', exact: true }).click();
  const response = await dryResponse;
  expect(response.status()).toBe(202);
  const result = (await response.json()) as {
    run: { id: string; status: string; is_dry_run: boolean };
    steps: unknown[];
  };
  expect(result.run.is_dry_run).toBe(true);
  expect(result.run.status).toBe('running');
  expect(result.steps).toHaveLength(0);
  // Receipt links to the actual dry-run record; graph inspection lives there.
  await expect(dialog.getByRole('application', { name: 'Холст процесса' })).toHaveCount(0);
  await expect(dialog.getByRole('link', { name: 'Открыть запуск' })).toHaveAttribute(
    'href',
    `/runs/${result.run.id}`,
  );
  await expect(dialog.getByText(/изменений не внесено/)).toBeVisible();
  await page.screenshot({ path: info.outputPath('template-dry-run.png'), fullPage: true });

  let realRequests = 0;
  page.on('request', (request) => {
    if (
      request.method() === 'POST' &&
      new URL(request.url()).pathname === `/api/templates/${TEMPLATE_NAME}/run`
    )
      realRequests++;
  });
  await dialog.getByRole('button', { name: 'Запустить', exact: true }).click();
  const confirm = page.getByRole('dialog');
  await expect(
    confirm.getByRole('heading', { name: 'Запустить процесс на источниках?' }),
  ).toBeVisible();
  await expect(confirm.getByRole('button', { name: 'Подтвердить запуск' })).toBeDisabled();
  await confirm.getByRole('textbox', { name: /Введите «запустить»/ }).fill('запустить');
  await expect(confirm.getByRole('button', { name: 'Подтвердить запуск' })).toBeEnabled();
  await page.screenshot({ path: info.outputPath('template-run-confirmation.png'), fullPage: true });
  await confirm.getByRole('button', { name: 'Отмена' }).click();
  await expect(
    page.getByRole('dialog').getByRole('button', { name: 'Запустить', exact: true }),
  ).toBeVisible();
  expect(realRequests).toBe(0);
  await page.getByRole('dialog').getByRole('link', { name: 'Открыть запуск' }).click();
  await expect(page).toHaveURL(new RegExp(`/runs/${result.run.id}$`));

  if (info.project.name === 'desktop') {
    // The real canvas first mounts inside a closed disclosure on the run page.
    const graphPath = `/api/runs/${result.run.id}/graph`;
    const graphResponse = await page.request.get(graphPath);
    expect(graphResponse.status()).toBe(200);
    const frozen = await graphResponse.json();
    const graph = page.getByTestId('canvas');
    const disclosure = graph.locator('xpath=ancestor::details[1]');
    await expect(disclosure).not.toHaveAttribute('open');
    await disclosure.locator('summary').click();
    await expect(graph).toHaveAttribute('data-fitted', 'true');
    const frame = await graph.boundingBox();
    const start = await page.getByTestId('canvas-node-lookup').boundingBox();
    if (!frame || !start) throw new Error('Opened graph was not measured');
    expect(frame.width).toBeGreaterThan(520);
    expect(start.x).toBeGreaterThanOrEqual(frame.x);
    expect(start.y).toBeGreaterThanOrEqual(frame.y);
    expect(start.x + start.width).toBeLessThanOrEqual(frame.x + frame.width);
    await expect(page.getByRole('button', { name: /Сохранить/ })).toHaveCount(0);
    const zoomLabel = page.getByText(/^\d+%$/);
    const fittedZoom = Number.parseInt((await zoomLabel.textContent()) ?? '', 10);
    await page.getByRole('button', { name: 'Приблизить', exact: true }).click();
    await expect(zoomLabel).not.toHaveText(`${String(fittedZoom)}%`);
    const increasedZoom = Number.parseInt((await zoomLabel.textContent()) ?? '', 10);
    expect(increasedZoom).toBeGreaterThan(fittedZoom);
    const element = await graph.elementHandle();
    await disclosure.locator('summary').click();
    await disclosure.locator('summary').click();
    expect(await graph.evaluate((current, original) => current === original, element)).toBe(true);
    await expect(zoomLabel).toHaveText(`${String(increasedZoom)}%`);
    expect(await (await page.request.get(graphPath)).json()).toEqual(frozen);
    await page.screenshot({ path: info.outputPath('run-graph-disclosure.png'), fullPage: true });
  }
});
