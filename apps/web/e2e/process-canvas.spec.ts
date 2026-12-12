import { expect, test, type Page, type TestInfo } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import { nodeDisplayLabel } from '../src/components/urm/canvas/model/node-label';
import type { ProcessNode } from '../src/api';

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';

/** Действие из сида `seed-sources.mjs`: `inputs_schema` — пустой объект,
 * поэтому блок собирается и сохраняется без обязательных входов. */
const ACTION = 'directory.create_user';

function uniqueName(info: TestInfo) {
  return `e2e-canvas-${info.project.name}-${info.workerIndex}-${info.retry}-${Date.now()}`;
}

async function expectNoPageOverflow(page: Page) {
  const widths = await page.evaluate(() => ({
    client: document.documentElement.clientWidth,
    html: document.documentElement.scrollWidth,
    body: document.body.scrollWidth,
  }));
  expect(widths.html, JSON.stringify(widths)).toBeLessThanOrEqual(widths.client);
  expect(widths.body, JSON.stringify(widths)).toBeLessThanOrEqual(widths.client);
}

/** Создаёт черновик через UI и открывает его конструктор. */
async function createProcess(page: Page, name: string) {
  await page.goto('/processes');
  await expect(page.getByRole('heading', { name: 'Процессы' })).toBeVisible();
  await page.getByRole('button', { name: 'Новый процесс' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('textbox', { name: 'Имя (латиницей, через дефис)' }).fill(name);
  const created = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      new URL(response.url()).pathname === '/api/templates',
  );
  await dialog.getByRole('button', { name: 'Создать черновик' }).click();
  expect((await created).status()).toBe(201);
  // Созданный черновик открывается сразу — список больше не нужен.
  await expect(page.getByRole('heading', { name })).toBeVisible();
  await expect(page).toHaveURL(new RegExp(`/processes/${name}$`));
}

const inspector = (page: Page) => page.getByRole('dialog', { name: 'Параметры узла' });

/** Закрывает инспектор узкого экрана — вместе с ним уходит и выбор блока. */
async function closeInspector(page: Page) {
  const sheet = inspector(page);
  if (await sheet.isVisible()) {
    await sheet.getByRole('button', { name: 'Закрыть' }).click();
    await expect(sheet).toBeHidden();
  }
}

/** Палитра узкого экрана — Dialog; блок активируется Enter на кнопке. */
async function addBlock(page: Page, search: string, label: string) {
  await page.getByRole('button', { name: 'Добавить блок' }).click();
  const palette = page.getByRole('dialog', { name: 'Блоки процесса' });
  await expect(palette).toBeVisible();
  await palette.getByRole('textbox', { name: 'Поиск блока' }).fill(search);
  // Catalog descriptions precede the action ID; ID search still finds one option.
  const option = palette.getByRole('button', { name: label });
  await option.focus();
  await page.keyboard.press('Enter');
  await expect(palette).toBeHidden();
}

/** Связывает блоки через список: typeahead «Связать с…» и Enter. */
async function connect(page: Page, from: string, to: string) {
  await page.getByRole('button', { name: `Связать блок «${from}»` }).click();
  const target = page.getByRole('textbox', { name: `Куда связать блок «${from}»` });
  await target.fill(to);
  await target.press('Enter');
  await expect(target).toBeHidden();
}

const blockButton = (page: Page, id: string, type: ProcessNode['type']) =>
  page.getByRole('button', {
    name: `Выбрать блок «${nodeDisplayLabel({ id, type })}» · ${id}`,
    exact: true,
  });

async function selectBlock(page: Page, id: string, type: ProcessNode['type'] = 'condition') {
  await blockButton(page, id, type).click();
  await expect(inspector(page)).toBeVisible();
}

async function saveWithShortcut(page: Page, method: 'PUT' | 'POST', path: string) {
  const saved = page.waitForResponse(
    (response) =>
      response.request().method() === method && new URL(response.url()).pathname === path,
  );
  await page.keyboard.press('Control+s');
  return saved;
}

interface SavedBody {
  start: string;
  nodes: { id: string; ui?: { x: number; y: number }; action?: string }[];
  edges: { from: string; to: string | null; when?: string }[];
}

async function savedBody(page: Page, name: string): Promise<SavedBody> {
  const detail = await page.request.get(`/api/templates/${name}`);
  expect(detail.status()).toBe(200);
  const body = (await detail.json()) as { body: SavedBody };
  return body.body;
}

test.describe('конструктор процесса (узкий экран)', () => {
  test('сборка, переименование, сохранение, публикация и пробный запуск', async ({
    page,
  }, info: TestInfo) => {
    test.skip(info.project.name !== 'narrow', 'сборка через список блоков — путь узкого экрана'); // NOSONAR: каждый проект проверяет свой путь; пропуск намеренный
    const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
    expect(callback.status()).toBe(303);
    await page.waitForURL('**/');
    const name = uniqueName(info);
    await createProcess(page, name);
    await expect(page.getByRole('heading', { name: 'Блоки по порядку' })).toBeVisible();
    await expectNoPageOverflow(page);

    // Guard uses a declared boolean field, authored with the typed builder.
    await page.getByRole('button', { name: 'Форма запуска' }).click();
    const formEditor = page.getByRole('dialog', { name: 'Форма запуска' });
    await formEditor.getByRole('button', { name: 'Добавить поле' }).click();
    await formEditor.getByLabel('Машинное имя', { exact: true }).fill('enabled');
    await formEditor.getByLabel('Название поля', { exact: true }).fill('Enabled');
    await formEditor.getByRole('combobox', { name: 'Тип', exact: true }).click();
    await page.getByRole('option', { name: 'Флажок', exact: true }).click();
    await formEditor.getByRole('button', { name: 'Применить к черновику' }).click();

    // action → condition → ветка с guard и ветка по умолчанию, всё через список.
    await addBlock(page, ACTION, ACTION);
    await expect(inspector(page)).toBeVisible();
    await closeInspector(page);

    await addBlock(page, 'условие', 'Условие');
    await closeInspector(page);

    await addBlock(page, 'присваивание', 'Присваивание');
    await closeInspector(page);

    await connect(page, 'start', 'action_1');
    await connect(page, 'action_1', 'condition_1');
    await connect(page, 'condition_1', 'set_1');

    // Ветка по умолчанию у условия — связь с null («Завершить»); узел set_1 без
    // исходящих связей завершается после обработки.
    await selectBlock(page, 'condition_1');
    await expectNoPageOverflow(page);
    await inspector(page)
      .getByRole('combobox', { name: 'Условие перехода 1: Поле формы' })
      .selectOption('enabled');
    await inspector(page)
      .getByRole('combobox', { name: 'Условие перехода 1: Сравнение' })
      .selectOption('==');
    await inspector(page)
      .getByRole('combobox', { name: 'Условие перехода 1: Значение' })
      .selectOption('True');
    // Add the unconditional terminal only after the first edge has a guard.
    const finish = inspector(page).getByRole('button', { name: 'Завершить', exact: true });
    await finish.focus();
    await finish.press('Enter');
    await closeInspector(page);

    // Переименование переписывает концы связей, не меняя guard формы.
    await selectBlock(page, 'action_1', 'action');
    const idInput = inspector(page).getByRole('textbox', { name: 'Идентификатор' });
    await idInput.fill('lookup');
    const renamed = page.waitForResponse(
      (response) =>
        response.request().method() === 'POST' &&
        new URL(response.url()).pathname === '/api/templates/graph/rename-node',
    );
    await idInput.press('Enter');
    expect((await renamed).status()).toBe(200);
    await expect(inspector(page).getByRole('textbox', { name: 'Идентификатор' })).toHaveValue(
      'lookup',
    );
    await closeInspector(page);
    await expect(blockButton(page, 'lookup', 'action')).toBeVisible();
    await expect(blockButton(page, 'action_1', 'action')).toHaveCount(0);
    await selectBlock(page, 'condition_1');
    await expect(
      inspector(page).getByRole('combobox', { name: 'Условие перехода 1: Значение' }),
    ).toHaveValue('True');
    await closeInspector(page);

    const save = await saveWithShortcut(page, 'PUT', `/api/templates/${name}`);
    expect(save.status()).toBe(200);
    await expect(page.getByText('Есть несохранённые изменения')).toHaveCount(0);

    // Перезагрузка: позиции `ui` вернулись из GET /api/templates/{name} (черновик).
    await page.reload();
    await expect(page.getByRole('heading', { name: 'Блоки по порядку' })).toBeVisible();
    const body = await savedBody(page, name);
    expect(body.nodes.map((node) => node.id)).toEqual(['start', 'lookup', 'condition_1', 'set_1']);
    for (const node of body.nodes) {
      expect(node.ui, `у блока ${node.id} нет ui`).toBeDefined();
      expect(Number.isFinite(node.ui?.x)).toBe(true);
      expect(Number.isFinite(node.ui?.y)).toBe(true);
    }
    expect(body.edges).toContainEqual({
      from: 'condition_1',
      to: 'set_1',
      when: 'form.enabled == True',
    });
    expect(body.edges).toContainEqual({ from: 'condition_1', to: null });
    expect(body.edges.filter((edge) => edge.from === 'lookup')).toContainEqual({
      from: 'lookup',
      to: 'condition_1',
    });
    await expectNoPageOverflow(page);
    await page.screenshot({ path: info.outputPath('process-canvas-built.png'), fullPage: true });

    const published = page.waitForResponse(
      (response) =>
        response.request().method() === 'POST' &&
        new URL(response.url()).pathname === `/api/templates/${name}/publish`,
    );
    await page.getByRole('button', { name: 'Опубликовать' }).click();
    expect((await published).status()).toBe(200);
    await expect(page.getByRole('button', { name: 'Запустить', exact: true })).toBeVisible();
    // Current content remains editable; saving a change clears publication.
    await selectBlock(page, 'condition_1');
    await expect(
      inspector(page).getByRole('combobox', { name: 'Условие перехода 1: Поле формы' }),
    ).toBeEnabled();
    await expect(
      inspector(page).getByRole('combobox', { name: 'Условие перехода 1: Значение' }),
    ).toHaveValue('True');
    await expect(
      inspector(page).getByRole('button', { name: 'Завершить', exact: true }),
    ).toBeEnabled();
    await closeInspector(page);

    // Trial receipt links to its real run; the pinned graph is inspected there.
    await page.getByRole('button', { name: 'Запустить', exact: true }).click();
    const runDialog = page.getByRole('dialog', { name: `Запуск «${name}»` });
    await expect(runDialog).toBeVisible();
    const dry = page.waitForResponse(
      (response) =>
        response.request().method() === 'POST' &&
        new URL(response.url()).pathname === `/api/templates/${name}/dry-run`,
    );
    await runDialog.getByRole('button', { name: 'Проверить', exact: true }).click();
    const response = await dry;
    expect(response.status()).toBe(202);
    const result = (await response.json()) as { run: { id: string } };
    await expect(runDialog.getByText(/изменений не внесено/)).toBeVisible();
    await expect(runDialog.getByRole('application', { name: 'Холст процесса' })).toHaveCount(0);
    const detailLink = runDialog.getByRole('link', { name: 'Открыть запуск' });
    await expect(detailLink).toHaveAttribute('href', `/runs/${result.run.id}`);
    await detailLink.click();
    await expect(page).toHaveURL(new RegExp(`/runs/${result.run.id}$`));
    const graph = page.getByTestId('canvas');
    await graph.locator('xpath=ancestor::details[1]').locator('summary').click();
    await expect(graph).toHaveAttribute('data-fitted', 'true');
    const canvas = page.getByRole('application', { name: 'Холст процесса' });
    await expect(canvas).toBeVisible();
    await expect(page.getByText('Только чтение')).toBeVisible();
    await expect(page.getByTestId('canvas-node-lookup')).toBeVisible();
    // Стенд джобы e2e не поднимает воркер: прогон без шагов, текстовых статусов
    // нет. На полном стенде (E2E_FULL_STACK=1) воркер пишет статусы, и они
    // обязаны появиться текстом на карточке блока.
    if (process.env.E2E_FULL_STACK === '1') {
      await expect(
        canvas.getByText(/^(запланирован|выполняется|успешно|ошибка)$/).first(),
      ).toBeVisible({ timeout: 60_000 });
    }
    await expectNoPageOverflow(page);
    await page.screenshot({ path: info.outputPath('process-canvas-dry-run.png'), fullPage: true });
  });

  test('ошибка проверки видна на блоке и в поле', async ({ page }, info: TestInfo) => {
    test.skip(info.project.name !== 'narrow', 'сборка через список блоков — путь узкого экрана'); // NOSONAR: каждый проект проверяет свой путь; пропуск намеренный
    const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
    expect(callback.status()).toBe(303);
    await page.waitForURL('**/');
    const name = uniqueName(info);
    await createProcess(page, name);

    // Ветка с закрытым выражением: у условия остаётся guard без ветки по
    // умолчанию, и API отвергает черновик.
    await addBlock(page, 'условие', 'Условие');
    await closeInspector(page);
    await addBlock(page, 'присваивание', 'Присваивание');
    await closeInspector(page);
    await connect(page, 'start', 'condition_1');
    await connect(page, 'condition_1', 'set_1');
    await selectBlock(page, 'condition_1');
    await inspector(page).getByRole('textbox', { name: 'Условие перехода 1' }).fill('foo__bar');
    await closeInspector(page);

    const rejected = await saveWithShortcut(page, 'PUT', `/api/templates/${name}`);
    expect([400, 422]).toContain(rejected.status());

    // На блоке: счётчик ошибок в списке и метка нарушений на карточке холста.
    await expect(page.getByText(/Ошибок: \d+/)).toBeVisible();
    await expect(page.getByTestId('canvas-node-condition_1')).toHaveAttribute(
      'aria-label',
      /нарушений: \d+/,
    );
    // Поле связано с русской диагностикой, без сырого текста валидатора.
    await selectBlock(page, 'condition_1');
    const sheet = inspector(page);
    const diagnostic = sheet.getByRole('alert', { name: 'Ошибки поля' });
    await expect(diagnostic).toContainText('Проверьте выражение: оно пустое или содержит ошибку.');
    await expect(sheet.getByRole('textbox', { name: 'Условие перехода 1' })).toHaveAttribute(
      'aria-describedby',
      (await diagnostic.getAttribute('id')) ?? '',
    );
  });
});

test.describe('конструктор процесса (широкий экран)', () => {
  test('перетаскивание блока сохраняет ui со сдвигом на 80 px при zoom 1', async ({
    page,
  }, info: TestInfo) => {
    test.skip(info.project.name !== 'desktop', 'указатель — путь широкого экрана'); // NOSONAR: каждый проект проверяет свой путь; пропуск намеренный
    const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
    expect(callback.status()).toBe(303);
    await page.waitForURL('**/');
    const name = uniqueName(info);
    await createProcess(page, name);

    // Стартовый черновик идёт без `ui`: раскладка ставит блоки сама. Точку
    // отсчёта берём из положения блока на холсте, а не из сохранённого тела.
    const card = page.getByTestId('canvas-node-start');
    await expect(card).toBeVisible();
    await expect(page.getByTestId('canvas')).toHaveAttribute('data-fitted', 'true');
    const zoom = await page
      .getByTestId('canvas')
      .locator('div[style*="scale"]')
      .first()
      .evaluate((element) => {
        const match = /scale\(([\d.]+)\)/.exec((element as HTMLElement).style.transform);
        return match ? Number.parseFloat(match[1]) : 1;
      });
    const before = await card.evaluate((element) => ({
      x: Number.parseFloat((element as HTMLElement).style.left),
      y: Number.parseFloat((element as HTMLElement).style.top),
    }));
    const box = await card.boundingBox();
    if (!box) throw new Error('нет рамки блока start');
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
    await page.mouse.down();
    await page.mouse.move(box.x + box.width / 2 + 80, box.y + box.height / 2, { steps: 10 });
    await page.mouse.up();
    await expect(page.getByText('Есть несохранённые изменения')).toBeVisible();

    const save = await saveWithShortcut(page, 'PUT', `/api/templates/${name}`);
    expect(save.status()).toBe(200);
    const body = await savedBody(page, name);
    const startAfter = body.nodes.find((node) => node.id === 'start')?.ui;
    if (!startAfter) throw new Error('сдвиг не сохранил ui');
    // Экранные 80 px делятся на масштаб кадра и прилипают к сетке 8 px.
    const expected = Math.round((before.x + 80 / zoom) / 8) * 8;
    expect(startAfter.x).toBe(expected);
    expect(startAfter.y).toBe(Math.round(before.y));
  });
});
