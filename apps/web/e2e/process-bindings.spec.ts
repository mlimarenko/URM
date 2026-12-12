import { expect, test, type Locator, type Page, type TestInfo } from '@playwright/test';
import type { LaunchForm, ProcessBody, Violation } from '../src/api';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import { BINDING_FORM_SCHEMA, bindingProcessBody, diamondBindingBody } from './binding-fixtures';

function nameFor(info: TestInfo, suffix: string): string {
  return `e2e-bindings-${info.project.name}-${info.workerIndex}-${info.retry}-${Date.now()}-${suffix}`;
}

async function signIn(page: Page) {
  const callback = await signInAtKeycloak(
    page,
    'e2e-admin',
    process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '',
  );
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');
}

async function consumerPanel(page: Page, narrow: boolean): Promise<Locator> {
  if (narrow) {
    await page
      .getByRole('button', { name: 'Выбрать блок «Потребитель» · consumer', exact: true })
      .click();
    return page.getByRole('dialog', { name: 'Параметры узла' });
  }
  await page.getByTestId('canvas-node-consumer').click();
  return page.getByRole('complementary', { name: 'Параметры узла', exact: true });
}

async function closeInspector(page: Page) {
  const narrow = page.getByRole('dialog', { name: 'Параметры узла' });
  if (await narrow.isVisible())
    await narrow.getByRole('button', { name: 'Закрыть', exact: true }).click();
}

async function save(page: Page, name: string) {
  await closeInspector(page);
  const response = page.waitForResponse(
    (candidate) =>
      candidate.request().method() === 'PUT' &&
      new URL(candidate.url()).pathname === `/api/templates/${name}`,
  );
  await page.keyboard.press('Control+s');
  return response;
}

async function publish(page: Page, name: string) {
  const response = page.waitForResponse(
    (candidate) =>
      candidate.request().method() === 'POST' &&
      new URL(candidate.url()).pathname === `/api/templates/${name}/publish`,
  );
  await page.getByRole('button', { name: 'Опубликовать', exact: true }).click();
  expect((await response).status()).toBe(200);
}

async function catalogProducer(page: Page, name: string): Promise<LaunchForm> {
  const created = await page.request.post('/api/forms', {
    data: { name, schema: BINDING_FORM_SCHEMA },
  });
  expect(created.status()).toBe(201);
  const detail = (await created.json()) as { revision: number };
  const published = await page.request.post(`/api/forms/${name}/publish`, {
    data: { expected_revision: detail.revision },
  });
  expect(published.status()).toBe(200);
  return { kind: 'catalog', name };
}

async function fitsViewport(page: Page) {
  const size = await page.evaluate(() => ({
    width: document.documentElement.clientWidth,
    html: document.documentElement.scrollWidth,
    body: document.body.scrollWidth,
  }));
  expect(size.html).toBeLessThanOrEqual(size.width);
  expect(size.body).toBeLessThanOrEqual(size.width);
}

for (const origin of ['inline', 'catalog', 'action'] as const) {
  test(`typed ${origin} producer bindings preserve native values and publish through the real API`, async ({
    page,
  }, info) => {
    await signIn(page);
    const name = nameFor(info, origin);
    const producer =
      origin === 'action'
        ? 'action'
        : origin === 'catalog'
          ? await catalogProducer(page, `${name}-form`)
          : { kind: 'inline' as const, schema: BINDING_FORM_SCHEMA };
    const body = bindingProcessBody(producer);
    if (origin === 'inline')
      body.launch_form = {
        kind: 'inline',
        schema: {
          type: 'object',
          title: 'Binding launch',
          properties: { get: { type: 'string', title: 'Get' } },
          required: ['get'],
          additionalProperties: false,
        },
      };
    const created = await page.request.post('/api/templates', { data: { name, body } });
    expect(created.status()).toBe(201);
    await page.goto(`/processes/${name}`);
    const panel = await consumerPanel(page, info.project.name === 'narrow');
    for (const [field, title, literal] of [
      ['count', 'Count', 0],
      ['enabled', 'Enabled', false],
      ['names', 'Names', ['literal']],
    ] as const) {
      const control = panel.locator(`[data-action-input="inputs/${field}"]`);
      await control.getByRole('button', { name: 'Ссылка / выражение', exact: true }).click();
      await control.getByRole('button', { name: 'Вставить ссылку', exact: true }).click();
      const reference = `steps.producer.output.${field}`;
      const option = control.getByRole('button', { name: reference, exact: true });
      await expect(option).toBeVisible();
      await expect(
        control.getByRole('button', { name: 'steps.producer.output.credential', exact: true }),
      ).toHaveCount(0);
      await expect(
        control.getByRole('button', { name: 'steps.producer.output.text', exact: true }),
      ).toHaveCount(0);
      await option.focus();
      await page.keyboard.press('Enter');
      await expect(control.getByRole('textbox', { name: title, exact: true })).toHaveValue(
        `{{ ${reference} }}`,
      );
      await expect(control.getByRole('textbox', { name: title, exact: true })).toBeFocused();
      await control.getByRole('button', { name: 'Значение', exact: true }).click();
      if (typeof literal === 'number')
        await expect(control.getByRole('spinbutton', { name: title, exact: true })).toHaveValue(
          String(literal),
        );
      else if (typeof literal === 'boolean')
        await expect(control.getByRole('checkbox', { name: title, exact: true })).not.toBeChecked();
      else
        await expect(control.getByRole('textbox', { name: `${title} 1`, exact: true })).toHaveValue(
          literal[0],
        );
      await control.getByRole('button', { name: 'Ссылка / выражение', exact: true }).click();
      await expect(control.getByRole('textbox', { name: title, exact: true })).toHaveValue(
        `{{ ${reference} }}`,
      );
    }
    const text = panel.locator('[data-action-input="inputs/text"]');
    await text.getByRole('button', { name: 'Ссылка / выражение', exact: true }).click();
    await text.getByRole('button', { name: 'Вставить ссылку', exact: true }).click();
    await expect(
      text.getByRole('button', { name: 'steps.producer.output.credential', exact: true }),
    ).toHaveCount(0);
    await expect(
      text.getByRole('button', { name: 'steps.producer.output.count', exact: true }),
    ).toHaveCount(0);
    const stringReference =
      origin === 'action'
        ? 'steps.producer.output["display-name"]'
        : origin === 'inline'
          ? 'form.get'
          : 'steps.producer.output.text';
    await text.getByRole('button', { name: stringReference, exact: true }).click();
    await fitsViewport(page);
    await page.screenshot({
      path: info.outputPath(`typed-${origin}-bindings.png`),
      fullPage: true,
    });
    expect((await save(page, name)).status()).toBe(200);
    await publish(page, name);
    const published = await page.request.get(`/api/templates/${name}`);
    expect(published.status()).toBe(200);
    const snapshot = (await published.json()) as { published: boolean; body: ProcessBody };
    expect(snapshot.published).toBe(true);
    expect(snapshot.body.nodes.map((node) => node.id)).toEqual(['consumer', 'producer']);
    expect(snapshot.body.nodes[0]?.inputs).toMatchObject({
      count: '{{ steps.producer.output.count }}',
      enabled: '{{ steps.producer.output.enabled }}',
      names: '{{ steps.producer.output.names }}',
      text: `{{ ${stringReference} }}`,
    });
  });
}

test('a bracket binding follows canonical producer rename, undo/redo, save/reload and publish', async ({
  page,
}, info) => {
  await signIn(page);
  const name = nameFor(info, 'rename');
  const body = bindingProcessBody('action');
  const producer = body.nodes[1];
  if (!producer) throw new Error('Missing producer fixture');
  producer.id = 'hyphen-id';
  body.start = 'hyphen-id';
  body.edges = [{ from: 'hyphen-id', to: 'consumer' }];
  expect((await page.request.post('/api/templates', { data: { name, body } })).status()).toBe(201);
  await page.goto(`/processes/${name}`);
  const consumer = await consumerPanel(page, info.project.name === 'narrow');
  const count = consumer.locator('[data-action-input="inputs/count"]');
  await count.getByRole('button', { name: 'Ссылка / выражение', exact: true }).click();
  await count.getByRole('button', { name: 'Вставить ссылку', exact: true }).click();
  await count.getByRole('button', { name: 'steps["hyphen-id"].output.count', exact: true }).click();
  await closeInspector(page);
  if (info.project.name === 'narrow')
    await page
      .getByRole('button', { name: 'Выбрать блок «Источник» · hyphen-id', exact: true })
      .click();
  else await page.getByTestId('canvas-node-hyphen-id').click();
  const identifier = page.getByRole('textbox', { name: 'Идентификатор', exact: true });
  await identifier.fill('renamed_producer');
  const renamed = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      new URL(response.url()).pathname === '/api/templates/graph/rename-node',
  );
  await identifier.press('Enter');
  expect((await renamed).status()).toBe(200);
  await expect(page.getByRole('textbox', { name: 'Идентификатор', exact: true })).toHaveValue(
    'renamed_producer',
  );
  await expect(page.getByRole('textbox', { name: 'Идентификатор', exact: true })).toBeFocused();
  await closeInspector(page);
  await page.getByRole('button', { name: 'Отменить', exact: true }).click();
  if (info.project.name === 'narrow')
    await page
      .getByRole('button', { name: 'Выбрать блок «Источник» · hyphen-id', exact: true })
      .click();
  await expect(page.getByRole('textbox', { name: 'Идентификатор', exact: true })).toHaveValue(
    'hyphen-id',
  );
  await closeInspector(page);
  await page.getByRole('button', { name: 'Вернуть', exact: true }).click();
  if (info.project.name === 'narrow')
    await page
      .getByRole('button', { name: 'Выбрать блок «Источник» · renamed_producer', exact: true })
      .click();
  await expect(page.getByRole('textbox', { name: 'Идентификатор', exact: true })).toHaveValue(
    'renamed_producer',
  );
  expect((await save(page, name)).status()).toBe(200);
  await page.reload();
  const reloaded = await consumerPanel(page, info.project.name === 'narrow');
  await expect(
    reloaded
      .locator('[data-action-input="inputs/count"]')
      .getByRole('textbox', { name: 'Count', exact: true }),
  ).toHaveValue('{{ steps["renamed_producer"].output.count }}');
  await fitsViewport(page);
  await page.screenshot({ path: info.outputPath('renamed-binding.png'), fullPage: true });
  await closeInspector(page);
  await publish(page, name);
  const snapshot = (await (await page.request.get(`/api/templates/${name}`)).json()) as {
    body: ProcessBody;
  };
  expect(snapshot.body.start).toBe('renamed_producer');
  expect(snapshot.body.nodes[0]?.inputs?.count).toBe(
    '{{ steps["renamed_producer"].output.count }}',
  );
});

test('an unsafe diamond is rejected at create and failed authoring cannot be published', async ({
  page,
}, info) => {
  await signIn(page);
  const name = nameFor(info, 'diamond');
  const rejected = await page.request.post('/api/templates', {
    data: { name: `${name}-rejected`, body: diamondBindingBody() },
  });
  expect(rejected.status()).toBe(422);
  const errors = (await rejected.json()) as { violations: Violation[] };
  expect(
    errors.violations.some(
      (error) => error.code === 'steps_reference' && error.path === '/nodes/0/inputs/count',
    ),
  ).toBe(true);

  // A public write cannot persist that invalid graph. Start with the same
  // topology but a literal, then prove the real failed save binds its field and
  // leaves publication disabled rather than publishing an unrelated stored body.
  const body = diamondBindingBody();
  body.nodes[0]!.inputs = { ...body.nodes[0]?.inputs, count: 0 };
  expect((await page.request.post('/api/templates', { data: { name, body } })).status()).toBe(201);
  await page.goto(`/processes/${name}`);
  const panel = await consumerPanel(page, info.project.name === 'narrow');
  const count = panel.locator('[data-action-input="inputs/count"]');
  await count.getByRole('button', { name: 'Ссылка / выражение', exact: true }).click();
  await count.getByRole('button', { name: 'Вставить ссылку', exact: true }).click();
  await expect(
    count.getByRole('button', { name: 'steps.producer.output.count', exact: true }),
  ).toHaveCount(0);
  await count
    .getByRole('textbox', { name: 'Count', exact: true })
    .fill('{{ steps.producer.output.count }}');
  const saved = await save(page, name);
  expect(saved.status()).toBe(422);
  const saveErrors = (await saved.json()) as { violations: Violation[] };
  expect(
    saveErrors.violations.some(
      (error) => error.code === 'steps_reference' && error.path === '/nodes/0/inputs/count',
    ),
  ).toBe(true);
  await expect(page.getByRole('button', { name: 'Опубликовать', exact: true })).toBeDisabled();
  const addressedPanel = await consumerPanel(page, info.project.name === 'narrow');
  const addressed = addressedPanel.locator('[data-action-input="inputs/count"]');
  await expect(addressed.getByRole('alert')).toBeVisible();
  await expect(addressed.getByRole('textbox', { name: 'Count', exact: true })).toHaveAttribute(
    'aria-invalid',
    'true',
  );
});
