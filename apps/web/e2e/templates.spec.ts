import { expect, test, type Page, type TestInfo } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import { nodeDisplayLabel } from '../src/components/urm/canvas/model/node-label';
import { translate } from '../src/i18n/messages';

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';

function uniqueName(info: TestInfo) {
  return `e2e-template-${info.project.name}-${info.workerIndex}-${info.retry}-${Date.now()}`;
}

/** Узкий экран выбирает блок в упорядоченном списке, широкий — на холсте. */
async function selectBlock(page: Page, id: string) {
  if ((page.viewportSize()?.width ?? 0) < 1024) {
    const label = nodeDisplayLabel({
      id,
      type: 'set',
      name: translate('processStarterTitle', 'ru'),
    });
    await page
      .getByRole('button', { name: `Выбрать блок «${label}» · ${id}`, exact: true })
      .click();
    return;
  }
  const card = page.getByTestId(`canvas-node-${id}`);
  // Кадр вписывается после первого измерения: до этого блоки могут сдвинуться.
  await expect(page.getByTestId('canvas')).toHaveAttribute('data-fitted', 'true');
  await card.click();
}

/** Инспектор узкого экрана — выезжающая панель; на широком он всегда на месте. */
async function closeInspector(page: Page) {
  const sheet = page.getByRole('dialog', { name: 'Параметры узла' });
  if (await sheet.isVisible()) {
    await sheet.getByRole('button', { name: 'Закрыть' }).click();
    await expect(sheet).toBeHidden();
  }
}

/** Ctrl+S сохраняет черновик: слушатель висит на window (canvas-workspace). */
async function saveWithShortcut(page: Page, method: 'PUT' | 'POST', path: string) {
  const saved = page.waitForResponse(
    (response) =>
      response.request().method() === method && new URL(response.url()).pathname === path,
  );
  await page.keyboard.press('Control+s');
  return saved;
}

test('replacing a published process clears publication and stale writes preserve editor content', async ({
  page,
}, info: TestInfo) => {
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');
  const name = uniqueName(info);
  await page.goto('/processes');
  await expect(page.getByRole('heading', { name: 'Процессы' })).toBeVisible();
  await page.getByRole('button', { name: 'Новый процесс' }).click();
  const createForm = page.getByRole('dialog');
  await createForm.getByRole('textbox', { name: 'Имя (латиницей, через дефис)' }).fill(name);
  const createResponse = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      new URL(response.url()).pathname === '/api/templates',
  );
  await createForm.getByRole('button', { name: 'Создать черновик' }).click();
  expect((await createResponse).status()).toBe(201);
  // Созданный черновик открывается сразу: сначала конструктор, затем список.
  await expect(page.getByRole('heading', { name })).toBeVisible();
  await page.goto('/processes');
  const processLink = page.getByRole('link', { name: new RegExp(name) });
  await expect(processLink).toContainText('черновик');
  await processLink.click();
  await expect(page.getByRole('heading', { name })).toBeVisible();

  // Черновик правится прямо в конструкторе: диалог старого редактора убран.
  await expect(page.getByText('Есть несохранённые изменения')).toHaveCount(0);
  await selectBlock(page, 'start');
  await page.getByRole('textbox', { name: 'Значение 1' }).fill('published content');
  await expect(page.getByText('Есть несохранённые изменения')).toBeVisible();
  await closeInspector(page);
  const saveResponse = await saveWithShortcut(page, 'PUT', `/api/templates/${name}`);
  expect(saveResponse.status()).toBe(200);
  await expect(page.getByText('Есть несохранённые изменения')).toHaveCount(0);
  await page.screenshot({ path: info.outputPath('process-draft.png'), fullPage: true });

  const publishResponse = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      new URL(response.url()).pathname === `/api/templates/${name}/publish`,
  );
  await page.getByRole('button', { name: 'Опубликовать' }).click();
  expect((await publishResponse).status()).toBe(200);
  await page.reload();
  await page.screenshot({ path: info.outputPath('process-published.png'), fullPage: true });
  const current = await page.request.get(`/api/templates/${name}`);
  expect(current.status()).toBe(200);
  const first = (await current.json()) as {
    revision: number;
    published: boolean;
    body: { nodes: Array<{ id: string; values?: { note?: string } }> };
  };
  expect(first.published).toBe(true);
  expect(first.body.nodes.find((node) => node.id === 'start')?.values?.note).toBe(
    'published content',
  );
  await selectBlock(page, 'start');
  await page.getByRole('textbox', { name: 'Значение 1' }).fill('replacement content');
  await closeInspector(page);
  await expect(page.getByText('Есть несохранённые изменения')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Запустить', exact: true })).toHaveCount(0);
  const nextResponse = await saveWithShortcut(page, 'PUT', `/api/templates/${name}`);
  expect(nextResponse.status()).toBe(200);
  await expect(page.getByText('Есть несохранённые изменения')).toHaveCount(0);
  const second = await page.request.get(`/api/templates/${name}`);
  expect(second.status()).toBe(200);
  const next = (await second.json()) as {
    revision: number;
    published: boolean;
    execution_manifest: unknown;
    body: { nodes: Array<{ id: string; values?: { note?: string } }> };
  };
  expect(next.published).toBe(false);
  expect(next.revision).toBeGreaterThan(first.revision);
  expect(next.execution_manifest).toBeNull();
  expect(next.body.nodes.find((node) => node.id === 'start')?.values?.note).toBe(
    'replacement content',
  );

  // A competing writer advances the server without replacing the open editor.
  const competingBody = {
    ...next.body,
    nodes: next.body.nodes.map((node) =>
      node.id === 'start' ? { ...node, values: { note: 'other editor' } } : node,
    ),
  };
  const competing = await page.request.put(`/api/templates/${name}`, {
    data: { expected_revision: next.revision, body: competingBody },
  });
  expect(competing.status()).toBe(200);
  const stalePublish = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      new URL(response.url()).pathname === `/api/templates/${name}/publish`,
  );
  await page.getByRole('button', { name: 'Опубликовать', exact: true }).click();
  expect((await stalePublish).status()).toBe(409);
  await selectBlock(page, 'start');
  const value = page.getByRole('textbox', { name: 'Значение 1' });
  await expect(value).toHaveValue('replacement content');
  await value.fill('unsaved local content');
  await closeInspector(page);
  expect((await saveWithShortcut(page, 'PUT', `/api/templates/${name}`)).status()).toBe(409);
  await expect(page.getByText('Есть несохранённые изменения')).toBeVisible();
  await selectBlock(page, 'start');
  await expect(page.getByRole('textbox', { name: 'Значение 1' })).toHaveValue(
    'unsaved local content',
  );
  const stored = await page.request.get(`/api/templates/${name}`);
  expect((await stored.json()).body).toEqual(competingBody);
});
