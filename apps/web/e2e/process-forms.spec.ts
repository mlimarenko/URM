import { expect, test, type Locator, type Page, type TestInfo } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import type { ProcessBody } from '../src/api';
import { publishCurrentProcess as publish } from './process-fixtures';

const EMPTY_SCHEMA = {
  type: 'object',
  title: 'Launch',
  properties: {},
  required: [],
  additionalProperties: false,
};

function processBody(launchForm: Record<string, unknown>) {
  return {
    schema_version: 1,
    launch_form: launchForm,
    start: 'done',
    nodes: [{ id: 'done', type: 'set', values: {} }],
    edges: [],
  };
}

async function signIn(page: Page) {
  const response = await signInAtKeycloak(
    page,
    'e2e-admin',
    process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '',
  );
  expect(response.status()).toBe(303);
  await page.waitForURL('**/');
}

function uniqueName(info: TestInfo) {
  return `e2e-form-${info.project.name}-${info.workerIndex}-${info.retry}-${Date.now()}`;
}

async function createProcess(page: Page, name: string, launchForm: Record<string, unknown>) {
  const response = await page.request.post('/api/templates', {
    data: { name, body: processBody(launchForm) },
  });
  expect(response.status()).toBe(201);
}

async function assertFits(page: Page) {
  const sizes = await page.evaluate(() => ({
    width: document.documentElement.clientWidth,
    document: document.documentElement.scrollWidth,
    body: document.body.scrollWidth,
  }));
  expect(sizes.document).toBeLessThanOrEqual(sizes.width);
  expect(sizes.body).toBeLessThanOrEqual(sizes.width);
}

async function addField(page: Page, dialog: Locator, name: string, title: string, kind: string) {
  await dialog.getByRole('button', { name: 'Добавить поле' }).click();
  await dialog.getByLabel('Машинное имя', { exact: true }).fill(name);
  await dialog.getByLabel('Название поля', { exact: true }).fill(title);
  await dialog.getByRole('combobox', { name: 'Тип', exact: true }).click();
  await page.getByRole('option', { name: kind, exact: true }).click();
}

test('a process-local form authors all field types and sends typed answers from its published schema', async ({
  page,
}, info) => {
  await signIn(page);
  const name = uniqueName(info);
  await createProcess(page, name, { kind: 'inline', schema: EMPTY_SCHEMA });
  await page.goto(`/processes/${name}`);
  await page.getByRole('button', { name: 'Форма запуска' }).click();
  const editor = page.getByRole('dialog', { name: 'Форма запуска' });
  const fields = [
    ['login', 'Login', 'Текст'],
    ['email', 'Email', 'Почта'],
    ['day', 'Day', 'Дата'],
    ['credential', 'Credential', 'Секрет'],
    ['choice', 'Choice', 'Список'],
    ['enabled', 'Enabled', 'Флажок'],
    ['count', 'Count', 'Число'],
  ];
  for (const [key, title, kind] of fields) {
    if (!key || !title || !kind) throw new Error('Incomplete field fixture');
    await addField(page, editor, key, title, kind);
    if (key === 'choice')
      await editor.getByLabel('Варианты (по одному в строке)').fill('alpha\nbeta');
    if (key === 'enabled' || key === 'count') {
      await editor.getByRole('checkbox', { name: 'Обязательное', exact: true }).check();
      await editor
        .getByRole('checkbox', { name: 'Задать значение по умолчанию', exact: true })
        .check();
      if (key === 'count')
        await editor.getByRole('spinbutton', { name: 'Значение по умолчанию' }).fill('0');
    }
    if (key === 'credential')
      await expect(
        editor.getByRole('checkbox', { name: 'Задать значение по умолчанию' }),
      ).toHaveCount(0);
    await editor.getByRole('button', { name: `Настроить поле «${title}»` }).click();
  }
  await assertFits(page);
  expect((await new AxeBuilder({ page }).include('[role="dialog"]').analyze()).violations).toEqual(
    [],
  );
  await page.screenshot({ path: info.outputPath('process-form-editor.png'), fullPage: true });
  await editor.getByRole('button', { name: 'Применить к черновику' }).click();
  const saved = page.waitForResponse(
    (response) =>
      response.request().method() === 'PUT' &&
      new URL(response.url()).pathname === `/api/templates/${name}`,
  );
  await page.keyboard.press('Control+s');
  expect((await saved).status()).toBe(200);
  const publication = await publish(page, name);
  await page.reload();
  await page.getByRole('button', { name: 'Запустить', exact: true }).click();
  const form = page.getByRole('dialog');
  await expect(form.getByLabel('Enabled', { exact: true })).not.toBeChecked();
  await expect(form.getByLabel('Count', { exact: true })).toHaveValue('0');
  await expect(form.getByLabel('Credential', { exact: true })).toHaveAttribute('type', 'password');
  await form.getByLabel('Login', { exact: true }).fill('form-fixture');
  await form.getByLabel('Email', { exact: true }).fill('fixture@example.test');
  await form.getByLabel('Day', { exact: true }).fill('2026-10-03');
  await form.getByRole('combobox', { name: 'Choice' }).click();
  await page.getByRole('option', { name: 'alpha', exact: true }).click();
  await assertFits(page);
  expect((await new AxeBuilder({ page }).include('[role="dialog"]').analyze()).violations).toEqual(
    [],
  );
  await page.screenshot({ path: info.outputPath('process-form-launch.png'), fullPage: true });
  const dry = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      new URL(response.url()).pathname === `/api/templates/${name}/dry-run`,
  );
  await form.getByRole('button', { name: 'Проверить', exact: true }).click();
  const response = await dry;
  expect(response.status()).toBe(202);
  const result = (await response.json()) as { run: { id: string } };
  await expect(form.getByRole('link', { name: 'Открыть запуск' })).toHaveAttribute(
    'href',
    `/runs/${result.run.id}`,
  );
  await expect(form.getByRole('application', { name: 'Холст процесса' })).toHaveCount(0);
  expect(response.request().postDataJSON()).toEqual({
    variables: {
      enabled: false,
      count: 0,
      login: 'form-fixture',
      email: 'fixture@example.test',
      day: '2026-10-03',
      choice: 'alpha',
    },
    expected_revision: publication,
  });
});

test('conditional fields round-trip, stay frozen and submit without hidden secrets', async ({
  page,
}, info) => {
  await signIn(page);
  const name = uniqueName(info);
  const condition = { field: 'enabled', operator: '==', literal: true };
  const schema = {
    ...EMPTY_SCHEMA,
    title: 'Conditional',
    required: ['credential'],
    properties: {
      enabled: { type: 'boolean', title: 'Enabled', default: false },
      note: { type: 'string', title: 'Note', default: 'fresh', 'x-urm-visible-if': condition },
      credential: {
        type: 'string',
        title: 'Credential',
        writeOnly: true,
        format: 'password',
        'x-urm-visible-if': condition,
      },
    },
  };
  await createProcess(page, name, { kind: 'inline', schema });
  await page.goto(`/processes/${name}`);
  await page.getByRole('button', { name: 'Форма запуска' }).click();
  const editor = page.getByRole('dialog');
  await editor.getByRole('button', { name: 'Настроить поле «Note»' }).click();
  await expect(editor.getByRole('combobox', { name: 'Видимость' })).toHaveText('Показать, если');
  const literal = editor.getByRole('combobox', { name: 'Значение', exact: true });
  await expect(literal).toHaveText('True');
  await literal.scrollIntoViewIfNeeded();
  await expect(literal).toBeInViewport({ ratio: 1 });
  expect(
    await literal.evaluate((element) => {
      for (let node = element.parentElement; node; node = node.parentElement) {
        if (node.scrollWidth > node.clientWidth + 1) return false;
        if (node.getAttribute('role') === 'dialog') break;
      }
      return true;
    }),
  ).toBe(true);
  await editor.getByRole('button', { name: 'Применить к черновику' }).click();
  const saved = page.waitForResponse(
    (response) =>
      response.request().method() === 'PUT' &&
      new URL(response.url()).pathname === `/api/templates/${name}`,
  );
  await page.keyboard.press('Control+s');
  expect((await saved).status()).toBe(200);
  await publish(page, name);
  const frozen = await page.request.get(`/api/templates/${name}/run-form`);
  expect(frozen.status()).toBe(200);
  const published = (await frozen.json()) as { revision: number; schema: Record<string, unknown> };
  expect(published.schema).toMatchObject({
    properties: {
      note: { 'x-urm-visible-if': condition },
      credential: { 'x-urm-visible-if': condition },
    },
  });
  await page.reload();
  await page.getByRole('button', { name: 'Запустить', exact: true }).click();
  const launch = page.getByRole('dialog');
  await expect(launch.getByLabel('Enabled', { exact: true })).not.toBeChecked();
  await expect(launch.getByLabel('Credential', { exact: true })).toHaveCount(0);
  await launch.getByLabel('Enabled', { exact: true }).check();
  await expect(launch.getByLabel('Note', { exact: true })).toHaveValue('fresh');
  await launch.getByLabel('Credential', { exact: true }).fill('ephemeral-fixture');
  await launch.getByLabel('Note', { exact: true }).fill('discard');
  await launch.getByLabel('Enabled', { exact: true }).uncheck();
  await expect(launch.getByLabel('Credential', { exact: true })).toHaveCount(0);
  const hidden = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      new URL(response.url()).pathname === `/api/templates/${name}/dry-run`,
  );
  await launch.getByRole('button', { name: 'Проверить', exact: true }).click();
  const hiddenResponse = await hidden;
  expect(hiddenResponse.status()).toBe(202);
  expect(hiddenResponse.request().postDataJSON()).toEqual({
    variables: { enabled: false },
    expected_revision: published.revision,
  });
  await launch.getByLabel('Enabled', { exact: true }).check();
  await expect(launch.getByLabel('Credential', { exact: true })).toHaveValue('');
  await expect(launch.getByLabel('Note', { exact: true })).toHaveValue('fresh');
  await launch.getByLabel('Credential', { exact: true }).fill('new-ephemeral-fixture');
  const shown = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      new URL(response.url()).pathname === `/api/templates/${name}/dry-run`,
  );
  await launch.getByRole('button', { name: 'Проверить', exact: true }).click();
  const shownResponse = await shown;
  expect(shownResponse.status()).toBe(202);
  expect(shownResponse.request().postDataJSON()).toEqual({
    variables: { enabled: true, note: 'fresh', credential: 'new-ephemeral-fixture' },
    expected_revision: published.revision,
  });
});

test('catalog reuse pins schemas and replacing a process rejects stale launches', async ({
  page,
}, info) => {
  await signIn(page);
  const name = uniqueName(info);
  const schema = {
    ...EMPTY_SCHEMA,
    title: name,
    properties: { count: { type: 'number', title: 'Count', default: 0 } },
    required: ['count'],
  };
  const created = await page.request.post('/api/forms', { data: { name, schema } });
  expect(created.status()).toBe(201);
  const detail = (await created.json()) as { revision: number };
  expect(
    (
      await page.request.post(`/api/forms/${name}/publish`, {
        data: { expected_revision: detail.revision },
      })
    ).status(),
  ).toBe(200);
  const first = `${name}-a`;
  await createProcess(page, first, { kind: 'inline', schema: EMPTY_SCHEMA });
  await page.goto(`/processes/${first}`);
  await page.getByRole('button', { name: 'Форма запуска' }).click();
  const editor = page.getByRole('dialog');
  await editor.getByRole('combobox', { name: 'Источник формы' }).click();
  await page.getByRole('option', { name: 'Переиспользовать из каталога' }).click();
  await editor.getByRole('combobox', { name: 'Каталожная форма', exact: true }).click();
  await page.getByRole('option', { name: `${name} · ${name}`, exact: true }).click();
  await expect(editor.getByLabel('Count', { exact: true })).toHaveValue('0');
  await editor.getByRole('button', { name: 'Применить к черновику' }).click();
  const saved = page.waitForResponse(
    (response) =>
      response.request().method() === 'PUT' &&
      new URL(response.url()).pathname === `/api/templates/${first}`,
  );
  await page.keyboard.press('Control+s');
  expect((await saved).status()).toBe(200);
  const firstPublication = await publish(page, first);
  const second = `${name}-b`;
  await createProcess(page, second, { kind: 'catalog', name });
  const secondPublication = await publish(page, second);
  const formCurrent = await page.request.get(`/api/forms/${name}`);
  const form = (await formCurrent.json()) as { revision: number };
  const next = await page.request.put(`/api/forms/${name}`, {
    data: {
      expected_revision: form.revision,
      schema: {
        ...schema,
        title: 'Changed',
        properties: { count: { type: 'number', title: 'Count', default: 42 } },
      },
    },
  });
  expect(next.status()).toBe(200);
  const replacement = (await next.json()) as { revision: number };
  expect(
    (
      await page.request.post(`/api/forms/${name}/publish`, {
        data: { expected_revision: replacement.revision },
      })
    ).status(),
  ).toBe(200);
  for (const [process, revision] of [
    [first, firstPublication],
    [second, secondPublication],
  ] as const) {
    const frozen = await page.request.get(`/api/templates/${process}/run-form`);
    expect(frozen.status()).toBe(200);
    expect(await frozen.json()).toEqual({ state: 'ready', revision, schema });
  }
  expect(
    (
      await page.request.put(`/api/templates/${first}`, {
        data: {
          expected_revision: firstPublication,
          body: processBody({ kind: 'inline', schema: EMPTY_SCHEMA }),
        },
      })
    ).status(),
  ).toBe(200);
  const draft = await page.request.get(`/api/templates/${first}`);
  expect(await draft.json()).toMatchObject({ published: false, execution_manifest: null });
  const staleDraft = await page.request.post(`/api/templates/${first}/dry-run`, {
    data: { variables: { count: 0 }, expected_revision: firstPublication },
  });
  expect(staleDraft.status()).toBe(409);
  await publish(page, first);
  const stale = await page.request.post(`/api/templates/${first}/dry-run`, {
    data: { variables: { count: 0 }, expected_revision: firstPublication },
  });
  expect(stale.status()).toBe(409);
});

async function createLateFormProcess(page: Page, name: string) {
  await page.goto('/processes');
  await page.getByRole('button', { name: 'Новый процесс' }).click();
  const create = page.getByRole('dialog');
  await create.getByRole('textbox', { name: 'Имя (латиницей, через дефис)' }).fill(name);
  await create.getByRole('button', { name: 'Создать черновик' }).click();
  await expect(page).toHaveURL(new RegExp(`/processes/${name}$`));
  const add = page.getByRole('button', { name: 'Добавить блок', exact: true });
  if (await add.isVisible()) await add.click();
  await page.getByRole('button', { name: 'Форма ответа', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Настроить форму' })).toBeVisible();
}

async function closeLateInspector(page: Page) {
  const sheet = page.getByRole('dialog', { name: 'Параметры узла' });
  if (await sheet.isVisible()) {
    await sheet.getByRole('button', { name: 'Закрыть', exact: true }).click();
    await expect(sheet).toBeHidden();
  } else {
    const close = page.getByRole('button', { name: 'Закрыть свойства', exact: true });
    if (await close.isVisible()) await close.click();
  }
}

async function selectLateForm(page: Page, narrow: boolean) {
  if (narrow)
    await page
      .getByRole('button', { name: 'Выбрать блок «Форма ответа» · form_1', exact: true })
      .click();
  else {
    await page.getByRole('button', { name: 'Показать целиком', exact: true }).click();
    await page.getByTestId('canvas-node-form_1').click();
  }
}

async function saveLateDraft(page: Page, name: string) {
  await closeLateInspector(page);
  const saved = page.waitForResponse(
    (response) =>
      response.request().method() === 'PUT' &&
      new URL(response.url()).pathname === `/api/templates/${name}`,
  );
  await page.keyboard.press('Control+s');
  return saved;
}

for (const origin of ['inline', 'catalog'] as const) {
  test(`late form ${origin} is authored in the builder and retains graph history and frozen schema`, async ({
    page,
  }, info) => {
    await signIn(page);
    const name = uniqueName(info);
    const narrow = info.project.name === 'narrow';
    const catalogSchema = {
      ...EMPTY_SCHEMA,
      title: name,
      properties: { count: { type: 'integer', title: 'Count', default: 0 } },
    };
    if (origin === 'catalog') {
      const created = await page.request.post('/api/forms', {
        data: { name, schema: catalogSchema },
      });
      expect(created.status()).toBe(201);
      const detail = (await created.json()) as { revision: number };
      expect(
        (
          await page.request.post(`/api/forms/${name}/publish`, {
            data: { expected_revision: detail.revision },
          })
        ).status(),
      ).toBe(200);
    }
    await createLateFormProcess(page, name);
    await page.getByRole('button', { name: 'Настроить форму' }).click();
    const editor = page.getByRole('dialog', { name: 'Поздняя форма' });
    if (origin === 'inline') {
      await addField(page, editor, 'count', 'Count', 'Целое');
    } else {
      await editor.getByRole('combobox', { name: 'Источник формы' }).click();
      await page.getByRole('option', { name: 'Переиспользовать из каталога' }).click();
      await editor.getByRole('combobox', { name: 'Каталожная форма', exact: true }).click();
      await page.getByRole('option', { name: `${name} · ${name}`, exact: true }).click();
    }
    await expect(editor.getByText('steps.form_1.output.count', { exact: true })).toBeVisible();
    await assertFits(page);
    expect(
      (await new AxeBuilder({ page }).include('[role="dialog"]').analyze()).violations,
    ).toEqual([]);
    await page.screenshot({
      path: info.outputPath(`late-form-${origin}-editor.png`),
      fullPage: true,
    });
    await editor.getByRole('button', { name: 'Применить к черновику' }).click();
    const formTrigger = page.getByRole('button', { name: 'Настроить форму', exact: true });
    await formTrigger.focus();
    await page.keyboard.press('Enter');
    await expect(editor).toBeVisible();
    await page.keyboard.press('Tab');
    await expect(editor.locator(':focus')).toHaveCount(1);
    await page.keyboard.press('Shift+Tab');
    await expect(editor.locator(':focus')).toHaveCount(1);
    await page.keyboard.press('Escape');
    await expect(editor).toBeHidden();
    await expect(formTrigger).toBeFocused();
    await page.getByRole('button', { name: 'Сделать стартовым' }).click();
    // The existing branch editor connects the form to the starter node on both viewports.
    await page.getByRole('button', { name: 'Завершить', exact: true }).click();
    await page.getByRole('button', { name: 'Открыть связь 1' }).click();
    await page.getByRole('combobox', { name: 'Следующий блок' }).selectOption('start');
    await closeLateInspector(page);
    await selectLateForm(page, narrow);
    await page.getByRole('button', { name: 'Удалить блок' }).click();
    await page
      .getByRole('dialog', { name: 'Удалить блок «form_1»?' })
      .getByRole('button', { name: 'Удалить', exact: true })
      .click();
    await expect(page.getByRole('dialog', { name: 'Удалить блок «form_1»?' })).toBeHidden();
    if (narrow) await expect(page.getByRole('dialog', { name: 'Параметры узла' })).toBeHidden();
    await page.getByRole('button', { name: 'Отменить', exact: true }).click();
    await selectLateForm(page, narrow);
    await page.getByRole('textbox', { name: 'Таймаут формы (необязательно)' }).fill('invalid');
    expect((await saveLateDraft(page, name)).status()).toBe(422);
    await selectLateForm(page, narrow);
    const timeout = page.getByRole('textbox', { name: 'Таймаут формы (необязательно)' });
    await expect(timeout).toHaveAttribute('aria-invalid', 'true');
    await expect(
      page
        .getByRole('alert')
        .filter({ hasText: /длитель|таймаут/i })
        .first(),
    ).toBeVisible();
    await timeout.fill('');
    const saved = await saveLateDraft(page, name);
    expect(saved.status()).toBe(200);
    const submitted = saved.request().postDataJSON() as { body: ProcessBody };
    const form = submitted.body.nodes.find((node) => node.id === 'form_1');
    expect(form).not.toHaveProperty('timeout');
    expect(form?.form?.kind).toBe(origin);
    expect(submitted.body.start).toBe('form_1');
    expect(submitted.body.edges).toContainEqual({ from: 'form_1', to: 'start' });
    await publish(page, name);
    const templatePath = `/api/templates/${name}`;
    const frozen = await page.request.get(templatePath);
    expect(frozen.status()).toBe(200);
    const before = (await frozen.json()) as {
      execution_manifest: { late_forms: Record<string, unknown> };
    };
    expect(before.execution_manifest.late_forms.form_1).toEqual(
      origin === 'catalog'
        ? catalogSchema
        : form?.form?.kind === 'inline'
          ? form.form.schema
          : undefined,
    );
    if (origin === 'catalog') {
      const current = await page.request.get(`/api/forms/${name}`);
      const { revision } = (await current.json()) as { revision: number };
      const next = await page.request.put(`/api/forms/${name}`, {
        data: { expected_revision: revision, schema: { ...catalogSchema, title: 'Replacement' } },
      });
      expect(next.status()).toBe(200);
      const replacement = (await next.json()) as { revision: number };
      expect(
        (
          await page.request.post(`/api/forms/${name}/publish`, {
            data: { expected_revision: replacement.revision },
          })
        ).status(),
      ).toBe(200);
      const unchanged = await page.request.get(templatePath);
      expect(unchanged.status()).toBe(200);
      expect(((await unchanged.json()) as typeof before).execution_manifest.late_forms).toEqual(
        before.execution_manifest.late_forms,
      );
    }
    await page.reload();
    await selectLateForm(page, narrow);
    await expect(page.getByRole('button', { name: 'Настроить форму' })).toBeVisible();
    await assertFits(page);
    await page.screenshot({
      path: info.outputPath(`late-form-${origin}-reopened.png`),
      fullPage: true,
    });
  });
}
