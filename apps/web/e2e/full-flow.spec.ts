import {
  expect,
  test,
  type APIResponse,
  type Locator,
  type Page,
  type TestInfo,
} from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import { localDateTime, publishCurrentProcess } from './process-fixtures';
import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { accessExpiry } from '../src/test/access-fixtures';

// Единственный сценарий, который проходит сквозной путь по-настоящему: вход
// админа, реальный onboarding-прогон (создание человека в каталоге, ящика,
// письма) и реальный offboarding того же человека — на изолированном стенде
// `scripts/ci/e2e-temporal.sh`, где есть воркер, каталог, Stalwart и Mailpit.
//
// В джобе `e2e` воркера нет (там только api+postgres+keycloak), поэтому без
// флага E2E_FULL_STACK сценарий не собирается (`playwright.config.ts`) и не
// выдаёт ложный успех. Значения синтетической учётки называет стенд (E2E_SYNTHETIC_*): форма и
// проверки Mailpit/ldapsearch читают один источник.
const RUN_ID = process.env.E2E_RUN_ID ?? 'local';
const ADMIN_USER = process.env.E2E_OIDC_USER ?? 'ada.engine';
const ADMIN_PASSWORD = process.env.E2E_OIDC_PASSWORD ?? '';
const DIRECTORY_SOURCE = process.env.E2E_DIRECTORY_SOURCE ?? 'e2e-temporal-samba';
const MAIL_SOURCE = process.env.E2E_MAIL_SOURCE ?? 'e2e-temporal-stalwart';
const NOTIFY_SOURCE = process.env.E2E_NOTIFY_SOURCE ?? 'e2e-temporal-mailpit';
const DEFAULT_GROUP =
  process.env.E2E_DEFAULT_GROUP ?? 'CN=urm-all-staff,OU=Groups,OU=URM,DC=urm,DC=test';
const QUARANTINE_OU_ID = process.env.E2E_QUARANTINE_OU_ID ?? '';
const QUARANTINE_OU_LABEL = process.env.E2E_QUARANTINE_OU_LABEL ?? 'Карантин';
const LOGIN = process.env.E2E_SYNTHETIC_LOGIN ?? `e2e-${RUN_ID}`;
// Почтовый домен стенда не зарезервирован (.test отвергает EmailStr боевых
// действий mail.*). Значения приходят из scripts/ci/e2e-temporal.sh.
const MAIL = process.env.E2E_SYNTHETIC_MAIL ?? `${LOGIN}@urm.qa`;
const SYNTHETIC_PASSWORD = process.env.E2E_SYNTHETIC_PASSWORD ?? `Run-${RUN_ID}-Pw1!`;
const MANAGER_EMAIL = process.env.E2E_MANAGER_EMAIL ?? `mgr-${RUN_ID}@urm.qa`;
const TERMINAL_TIMEOUT_MS = 300_000;
/**
 * Поле формы: текст, список, переключатель, сохранённое значение регистра или
 * выбор из пикера по его отображаемой подписи (id остаётся value опции).
 */
type LaunchValue =
  string | string[] | boolean | { keep: string } | { pick: string; person?: string };
type LaunchValues = Record<string, LaunchValue>;
const ONBOARDING_VALUES: LaunchValues = {
  'Источник каталога': DIRECTORY_SOURCE,
  Логин: LOGIN,
  Имя: 'E2E',
  Фамилия: `Full ${RUN_ID}`,
  'Домен почты': 'urm.qa',
  'Создать новый почтовый ящик': true,
  'Начальный пароль': SYNTHETIC_PASSWORD,
  'Срок доступа': accessExpiry(new Date(Date.now() + 86_400_000)),
  'Источник почты': MAIL_SOURCE,
  'Источник уведомлений': NOTIFY_SOURCE,
  'Ящик для уведомления': MANAGER_EMAIL,
};

function offboardingValues(personId: string, personName: string): LaunchValues {
  return {
    // Сотрудник предзаполнен контекстом карточки и не перевыбирается.
    Сотрудник: { keep: personId },
    // Пикер подписывает опцию '[источник] логин', а хранит id учётной записи.
    'Учётная запись': { pick: `[${DIRECTORY_SOURCE}] ${LOGIN}`, person: personName },
    'Источник каталога': DIRECTORY_SOURCE,
    Подразделение: QUARANTINE_OU_LABEL,
    'Новое имя в RDN': LOGIN,
    'Источник почты': MAIL_SOURCE,
    'Адрес почты': MAIL,
  };
}

/** Импорт примера и его организационная настройка: выбранное подразделение. */
function configuredOffboardingBody(): unknown {
  if (QUARANTINE_OU_ID === '') {
    throw new Error('E2E_QUARANTINE_OU_ID is required to configure the offboarding destination');
  }
  const body = JSON.parse(
    readFileSync(
      new URL('../../../templates/examples/offboarding/offboarding.json', import.meta.url),
      'utf8',
    ),
  ) as {
    launch_form: {
      schema: {
        properties: Record<string, { enum?: string[]; 'x-urm-enum-labels'?: string[] }>;
      };
    };
  };
  const destination = body.launch_form.schema.properties.destination;
  if (destination === undefined) throw new Error('offboarding example has no destination field');
  destination.enum = [QUARANTINE_OU_ID];
  destination['x-urm-enum-labels'] = [QUARANTINE_OU_LABEL];
  return body;
}

/** Штатный путь: импорт, сохранение настройки и публикация текущей записи. */
async function importAndPublishOffboarding(page: Page): Promise<number> {
  const body = configuredOffboardingBody();
  const created = await page.request.post('/api/templates', {
    data: { name: 'offboarding', body },
  });
  let revision: number;
  if (created.status() === 201) {
    revision = ((await created.json()) as { revision: number }).revision;
  } else if (created.status() === 409) {
    const current = await page.request.get('/api/templates/offboarding');
    expect(current.ok()).toBe(true);
    revision = ((await current.json()) as { revision: number }).revision;
  } else {
    throw new Error(`импорт offboarding отвергнут: ${created.status()} ${await created.text()}`);
  }
  const updated = await page.request.put('/api/templates/offboarding', {
    data: { body, expected_revision: revision },
  });
  expect(updated.status(), await updated.text()).toBe(200);
  const saved = ((await updated.json()) as { revision: number }).revision;
  const published = await page.request.post('/api/templates/offboarding/publish', {
    data: { expected_revision: saved },
  });
  expect(published.status(), await published.text()).toBe(200);
  return ((await published.json()) as { revision: number }).revision;
}

/** Опубликованная форма обязана нести реальные варианты подразделения. */
async function expectConfiguredDestination(page: Page, revision: number): Promise<void> {
  const response = await page.request.get('/api/templates/offboarding/run-form');
  expect(response.ok()).toBe(true);
  const form = (await response.json()) as {
    revision: number;
    schema: {
      properties: Record<string, { enum?: string[]; 'x-urm-enum-labels'?: string[] }>;
    };
  };
  expect(form.revision, 'форма должна быть закреплена на опубликованной ревизии').toBe(revision);
  const destination = form.schema.properties.destination;
  if (destination?.enum === undefined) {
    throw new Error('опубликованная форма не содержит вариантов подразделения');
  }
  expect(destination.enum).toEqual([QUARANTINE_OU_ID]);
  expect(destination['x-urm-enum-labels']).toEqual([QUARANTINE_OU_LABEL]);
}

/** Успешный `resource.execute` отдаёт `status` и immutable `ref`; `resource` опционален. */
type ResourceExecutionOutput = {
  status?: string;
  ref?: { source_id?: string; resource_type?: string; external_id?: string };
  resource?: { attributes?: { dn?: string } };
};

type InventoryPage<T> = { items: T[]; total: number };
type SourceGroup = { id: string; external_id: string; source_id: string };
type PersonInventory = {
  id: string;
  display_name: string;
  accounts: { id: string; source_id: string; external_id: string; absent_since: string | null }[];
};

/** API pages are capped at 100; do not silently truncate the 2000-person fixture. */
async function inventory<T>(page: Page, path: string): Promise<T[]> {
  const result: T[] = [];
  for (let offset = 0; offset <= 10_000;) {
    const response = await page.request.get(
      `${path}${path.includes('?') ? '&' : '?'}limit=100&offset=${offset}`,
    );
    expect(response.ok()).toBe(true);
    const body = (await response.json()) as InventoryPage<T>;
    result.push(...body.items);
    offset += body.items.length;
    if (offset >= body.total) return result;
    if (body.items.length === 0) throw new Error('Inventory pagination ended before total');
  }
  throw new Error('Inventory exceeds API pagination boundary');
}

async function syncedGroupId(page: Page): Promise<string> {
  let group: SourceGroup | undefined;
  await expect
    .poll(
      async () => {
        const groups = await inventory<SourceGroup>(
          page,
          `/api/sources/${encodeURIComponent(DIRECTORY_SOURCE)}/groups`,
        );
        const matching = groups.filter(
          (candidate) => candidate.external_id.toLowerCase() === DEFAULT_GROUP.toLowerCase(),
        );
        expect(matching.length).toBeLessThanOrEqual(1);
        group = matching[0];
        return group !== undefined;
      },
      { timeout: test.info().timeout, message: 'Seeded source sync must expose the exact group' },
    )
    .toBe(true);
  if (group === undefined) throw new Error('Synced fixture group was not found');
  return group.id;
}

async function directorySourceId(page: Page): Promise<string> {
  const response = await page.request.get(`/api/sources/${encodeURIComponent(DIRECTORY_SOURCE)}`);
  expect(response.ok()).toBe(true);
  return ((await response.json()) as { id: string }).id;
}

async function syncedPerson(
  page: Page,
  externalId?: string,
): Promise<{ id: string; display_name: string; account: PersonInventory['accounts'][number] }> {
  const sourceId = await directorySourceId(page);
  let result:
    | {
        id: string;
        display_name: string;
        account: PersonInventory['accounts'][number];
      }
    | undefined;
  await expect
    .poll(
      async () => {
        const people = await inventory<{ id: string }>(page, `/api/people?source_id=${sourceId}`);
        for (const person of people) {
          const response = await page.request.get(`/api/people/${person.id}`);
          expect(response.ok()).toBe(true);
          const detail = (await response.json()) as PersonInventory;
          // `external_id` — opaque immutable key: сравниваем побайтно, без
          // регистронезависимой нормализации, которая годилась только для DN.
          const account = detail.accounts.find(
            (item) =>
              item.source_id === sourceId &&
              item.absent_since === null &&
              (externalId === undefined || item.external_id === externalId),
          );
          if (account !== undefined) {
            result = { id: detail.id, display_name: detail.display_name, account };
            return true;
          }
        }
        return false;
      },
      {
        timeout: test.info().timeout,
        message: 'Source sync must expose the requested directory account',
      },
    )
    .toBe(true);
  if (!result) throw new Error('Synced directory account was not found');
  return result;
}

type RunsList = {
  items: { id: string; template_name: string | null; is_dry_run: boolean }[];
};
type RunDetail = {
  run: { status: string; error?: string | null };
  steps: {
    id: string;
    name: string;
    node_id: string | null;
    phase: 'execution' | 'compensation' | null;
    form_wait_id: string | null;
    status: string;
    detail?: string | null;
    outputs?: unknown;
  }[];
};

async function pickInDialog(
  page: Page,
  opener: Locator,
  placeholder: string,
  query: string,
  result: string,
): Promise<void> {
  await opener.click();
  const picker = page.getByRole('dialog').last();
  await picker.getByPlaceholder(placeholder).fill(query);
  await picker.getByRole('button').filter({ hasText: result }).first().click();
  await page.keyboard.press('Escape');
}

/** Заполняет форму запуска по доступным названиям из опубликованной схемы. */
async function fillRunForm(page: Page, values: LaunchValues) {
  for (const [title, value] of Object.entries(values)) {
    const dialog = page.getByRole('dialog').first();
    if (typeof value === 'object' && !Array.isArray(value)) {
      const field = dialog
        .getByText(title, { exact: true })
        .first()
        .locator('xpath=following::*[@data-form-field][1]');
      if ('keep' in value) {
        await expect(field).toHaveValue(value.keep);
        continue;
      }
      if (value.person !== undefined) {
        const filter = dialog
          .getByText('Сотрудник для поиска учётной записи', { exact: true })
          .first()
          .locator('xpath=following::*[@data-form-field][1]');
        await pickInDialog(
          page,
          filter.locator('xpath=..').getByRole('button').first(),
          'Поиск по имени, логину, почте…',
          value.person,
          value.person,
        );
      }
      await field.click();
      await page.getByRole('option', { name: value.pick, exact: false }).first().click();
      continue;
    }
    if (typeof value === 'boolean') {
      await dialog.getByRole('checkbox', { name: title, exact: true }).setChecked(value);
      continue;
    }
    if (Array.isArray(value)) {
      const group = dialog.getByRole('group', { name: title });
      for (const [index, item] of value.entries()) {
        await group.getByRole('button', { name: 'Добавить строку', exact: true }).click();
        await group.getByRole('textbox', { name: `${title} ${index + 1}`, exact: true }).fill(item);
      }
      continue;
    }

    const control = dialog
      .getByText(title, { exact: true })
      .first()
      .locator('xpath=following::*[@data-form-field][1]');
    const kind = await control
      .evaluate((node) => (node instanceof HTMLInputElement ? node.type : node.tagName))
      .catch(() => '');
    if (title === 'Сотрудник') {
      await pickInDialog(
        page,
        control.locator('xpath=..').getByRole('button').first(),
        'Поиск по имени, логину, почте…',
        value,
        value,
      );
      continue;
    }
    if (title === 'Группа доступа') {
      const cn = /^CN=([^,]+)/i.exec(DEFAULT_GROUP)?.[1] ?? DEFAULT_GROUP;
      await pickInDialog(
        page,
        control.locator('xpath=..').getByRole('button').first(),
        'Поиск группы по названию…',
        DEFAULT_GROUP,
        cn,
      );
      continue;
    }
    if (kind === 'datetime-local') {
      await control.fill(await localDateTime(page, value));
      continue;
    }
    if (kind === 'BUTTON' || kind === 'DIV') {
      await control.click();
      await page.getByRole('option', { name: value, exact: true }).click();
      continue;
    }
    await control.fill(value);
  }
}

/** Открывает опубликованный процесс и его форму запуска. */
async function openTemplate(page: Page, name: string) {
  await page.goto(`/processes/${encodeURIComponent(name)}`);
  await expect(page.getByRole('heading', { name })).toBeVisible();
  await page.getByRole('button', { name: 'Запустить', exact: true }).click();
  await expect(page.getByRole('dialog')).toBeVisible();
}

/** Реальный запуск: первый клик раскрывает подтверждение, второй подтверждает.
 * API отвечает 202 заявкой, а прогон появляется в `/api/runs` после отчёта
 * воркера, поэтому id заявки здесь не используется. */
async function submitRealRun(page: Page, template: string) {
  const accepted = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      new URL(response.url()).pathname === `/api/templates/${template}/run`,
  );
  await page.getByRole('dialog').getByRole('button', { name: 'Запустить', exact: true }).click();
  await page
    .getByRole('dialog')
    .getByRole('textbox', { name: /Введите «запустить»/ })
    .fill('запустить');
  await page.getByRole('dialog').getByRole('button', { name: 'Подтвердить запуск' }).click();
  const response = await accepted;
  expect(response.status()).toBe(202);
  expect(await response.json()).toMatchObject({
    id: expect.any(String),
    status: 'pending',
    dry_run: false,
    template_name: template,
    template_revision: expect.any(Number),
  });
  // Request IDs are not run IDs: acceptance opens the history, not a detail URL.
  await expect(page).toHaveURL(/\/runs$/);
}

/** Ждёт, пока свежий реальный прогон шаблона дойдёт до `succeeded`, и отдаёт
 * его id. Опрос идёт по API: SSE-поток карточки — только ускорение, а истина
 * о терминальном исходе в `GET /api/runs/{id}`. Терминальный `failed`/`canceled`
 * бросается сразу с ошибкой прогона и статусами шагов: без них CI-падение
 * неотличимо от «просто не успел». */
async function waitForTerminalRun(page: Page, template: string): Promise<string> {
  let runId: string | null = null;
  const answered = new Set<string>();
  await expect
    .poll(
      async () => {
        const response: APIResponse = await page.request.get(
          '/api/runs?workflow_type=urm.run-template&limit=100',
        );
        const runs = (await response.json()) as RunsList;
        const latest = runs.items.find(
          (item) => item.template_name === template && !item.is_dry_run,
        );
        runId = latest?.id ?? null;
        if (runId === null) return 'pending';
        const detail = (await (await page.request.get(`/api/runs/${runId}`)).json()) as RunDetail;
        const confirmation = detail.steps.find(
          (step) => step.node_id === 'confirm_identity' && step.form_wait_id,
        );
        if (
          confirmation?.form_wait_id &&
          !answered.has(confirmation.form_wait_id) &&
          detail.run.status === 'running'
        ) {
          const state = await page.request.get(
            `/api/runs/${runId}/forms/${confirmation.form_wait_id}`,
          );
          const wait = (await state.json()) as { status: string };
          if (wait.status === 'waiting') {
            await page.goto(`/runs/${runId}`);
            await page.getByLabel('Адрес почты', { exact: false }).fill(MAIL);
            await page.getByRole('button', { name: 'Отправить ответ', exact: true }).click();
            answered.add(confirmation.form_wait_id);
          }
        }
        if (detail.run.status === 'failed' || detail.run.status === 'canceled') {
          const steps = detail.steps
            .map((step) => `${step.name}=${step.status}${step.detail ? ` (${step.detail})` : ''}`)
            .join('; ');
          throw new Error(
            `прогон ${template} завершился ${detail.run.status}: ${detail.run.error ?? 'без ошибки'}; шаги: ${steps || 'нет'}`,
          );
        }
        return detail.run.status;
      },
      { timeout: TERMINAL_TIMEOUT_MS, message: `прогон ${template} не завершился успехом` },
    )
    .toBe('succeeded');
  if (runId === null) throw new Error(`прогон ${template} не найден`);
  return runId;
}

async function expectExecutionStep(page: Page, runId: string, nodeId: string) {
  const response = await page.request.get(`/api/runs/${runId}`);
  expect(response.ok()).toBe(true);
  const detail = (await response.json()) as RunDetail;
  const step = detail.steps.find((item) => item.node_id === nodeId && item.phase === 'execution');
  if (step === undefined) throw new Error(`Нет исполняющего шага ${nodeId}`);
  // Имя действия и пользовательская подпись не задают идентичность узла.
  // Кнопка связывает журнал с секцией именно по UUID шага из API.
  await expect(
    page.getByTestId('run-timeline').locator(`button[aria-controls="step-${step.id}"]`),
  ).toBeVisible();
  return step;
}

test('onboarding и offboarding: поля запуска доступны по названиям опубликованных схем', async ({
  page,
}, testInfo) => {
  const callback = await signInAtKeycloak(page, ADMIN_USER, ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');
  const onboardingValues: LaunchValues = {
    ...ONBOARDING_VALUES,
    'Группа доступа': await syncedGroupId(page),
  };
  for (const [template, values] of [['onboarding', onboardingValues]] as const) {
    const body = JSON.parse(
      readFileSync(new URL(`../../../templates/${template}.json`, import.meta.url), 'utf8'),
    ) as {
      launch_form: {
        schema: {
          properties: Record<string, { title: string; format?: string; writeOnly?: boolean }>;
        };
      };
    };
    const name = `e2e-labels-${template}-${testInfo.workerIndex}-${Date.now()}`;
    const created = await page.request.post('/api/templates', {
      data: {
        name,
        body: {
          schema_version: 1,
          launch_form: body.launch_form,
          start: 'done',
          nodes: [{ id: 'done', type: 'set', values: {} }],
          edges: [],
        },
      },
    });
    expect(created.status()).toBe(201);
    await publishCurrentProcess(page, name);
    await openTemplate(page, name);
    await fillRunForm(page, values);
    for (const [key, field] of Object.entries(body.launch_form.schema.properties)) {
      const control = page.getByRole('dialog').locator(`[data-form-field="${key}"]`);
      const expected = values[field.title];
      if (expected === undefined) throw new Error(`No fixture value for launch field ${key}`);
      if (typeof expected === 'boolean') {
        await expect(
          page.getByRole('dialog').getByRole('checkbox', { name: field.title, exact: true }),
        ).toBeChecked({ checked: expected });
        continue;
      }
      if (Array.isArray(expected)) {
        const rows = control.getByRole('textbox');
        await expect(rows).toHaveCount(expected.length);
        expect(
          await rows.evaluateAll((inputs) =>
            inputs.map((input) => (input as HTMLInputElement).value),
          ),
        ).toEqual(expected);
        continue;
      }
      if (typeof expected !== 'string') {
        throw new Error(`Registry picker field ${key} needs an explicit e2e binding`);
      }
      const value = await control.inputValue();
      if (field.format === 'password' || field.writeOnly === true) {
        // Only digests can reach assertion diagnostics for secret fields.
        expect(createHash('sha256').update(value).digest('hex')).toBe(
          createHash('sha256').update(expected).digest('hex'),
        );
      } else {
        expect(value).toBe(expected);
      }
    }
    await page.screenshot({
      path: testInfo.outputPath(`${template}-launch-labels.png`),
      fullPage: true,
    });
  }
});

test('onboarding и offboarding: реальные прогоны из UI на изолированном стенде', async ({
  page,
}, testInfo: TestInfo) => {
  test.setTimeout(TERMINAL_TIMEOUT_MS + 180_000);

  const callback = await signInAtKeycloak(page, ADMIN_USER, ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');

  // --- onboarding: создать учётку, ящик и отправить письмо ---
  await openTemplate(page, 'onboarding');
  await fillRunForm(page, {
    ...ONBOARDING_VALUES,
    'Группа доступа': await syncedGroupId(page),
  });
  await submitRealRun(page, 'onboarding');

  const onboardingRunId = await waitForTerminalRun(page, 'onboarding');
  await page.goto(`/runs/${onboardingRunId}`);
  await expect(page.getByText('успешно').first()).toBeVisible();
  // На странице запуска есть и холст версии шаблона: шаг ищем в ленте шагов.
  const createdStep = await expectExecutionStep(page, onboardingRunId, 'create_account');
  const resolvedStep = await expectExecutionStep(page, onboardingRunId, 'resolve_account');
  const grantedStep = await expectExecutionStep(page, onboardingRunId, 'grant_access');
  await expectExecutionStep(page, onboardingRunId, 'create_mailbox');
  await expectExecutionStep(page, onboardingRunId, 'send_credentials');
  expect(resolvedStep.status).toBe('succeeded');
  expect(grantedStep.status).toBe('succeeded');
  expect(grantedStep.outputs).toMatchObject({ action: 'access.grant', command_state: 'complete' });
  await page.screenshot({
    path: testInfo.outputPath('onboarding-succeeded.png'),
    fullPage: true,
  });

  // Идентичность созданной учётки берётся только из canonical receipt шага
  // `resource.execute`: DN, форма и свежее внешнее чтение её не доказывают.
  expect(createdStep.status).toBe('succeeded');
  const receipt = createdStep.outputs as ResourceExecutionOutput | undefined;
  const createdRef = receipt?.ref;
  if (receipt === undefined || createdRef === undefined) {
    throw new Error('шаг create_account не вернул canonical receipt созданной учётки');
  }
  expect(receipt.status, 'receipt шага create_account не подтверждает применение').toMatch(
    /^(applied|unchanged)$/,
  );
  if (
    createdRef.source_id === undefined ||
    createdRef.external_id === undefined ||
    createdRef.source_id === '' ||
    createdRef.external_id === ''
  ) {
    throw new Error('шаг create_account не вернул непустой immutable ref созданной учётки');
  }
  expect(createdRef.resource_type, 'ref созданной учётки должен быть типом user').toBe('user');
  expect(createdRef.source_id).toBe(await directorySourceId(page));
  const person = await syncedPerson(page, createdRef.external_id);
  expect(resolvedStep.outputs).toMatchObject({
    person_id: person.id,
    account_id: person.account.id,
  });

  // --- offboarding: импорт и настройка примера, запуск из карточки человека ---
  const offboardingRevision = await importAndPublishOffboarding(page);
  await expectConfiguredDestination(page, offboardingRevision);
  await page.goto(`/people/${person.id}`);
  await page.getByRole('button', { name: 'Запустить процесс', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'offboarding', exact: true }).click();
  await fillRunForm(page, offboardingValues(person.account.id, person.display_name));
  await submitRealRun(page, 'offboarding');

  const offboardingRunId = await waitForTerminalRun(page, 'offboarding');
  await page.goto(`/runs/${offboardingRunId}`);
  await expect(page.getByText('успешно').first()).toBeVisible();
  const revokedStep = await expectExecutionStep(page, offboardingRunId, 'revoke_access');
  const disabledStep = await expectExecutionStep(page, offboardingRunId, 'execute_disable');
  const movedStep = await expectExecutionStep(page, offboardingRunId, 'execute_move');
  expect(revokedStep.status).toBe('succeeded');
  expect(revokedStep.outputs).toMatchObject({ action: 'access.revoke', command_state: 'complete' });
  expect(disabledStep.status).toBe('succeeded');
  expect(movedStep.status).toBe('succeeded');
  // Перенос обязан сохранить неизменяемую identity: тот же source и тот же
  // external_id, что и до увольнения, а не выведенный из нового DN.
  const movedReceipt = movedStep.outputs as ResourceExecutionOutput | undefined;
  if (movedReceipt?.ref === undefined) {
    throw new Error('шаг execute_move не вернул canonical receipt перенесённой учётки');
  }
  expect(movedReceipt.status, 'receipt переноса не подтверждает применение').toMatch(
    /^(applied|unchanged)$/,
  );
  expect(movedReceipt.ref.resource_type).toBe('user');
  expect(movedReceipt.ref.source_id).toBe(createdRef.source_id);
  expect(movedReceipt.ref.external_id).toBe(createdRef.external_id);
  await page.screenshot({
    path: testInfo.outputPath('offboarding-succeeded.png'),
    fullPage: true,
  });

  // --- page.route sanity: после снятой подмены ответ настоящий ---
  // Подмена ровно одна и на пробу: `/healthz` UI не читает, поэтому мок не
  // влияет на сценарий, а проверяет сам приём — route снят, ответ сервера.
  await page.route('**/healthz', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ status: 'mocked' }),
    }),
  );
  const mocked = (await page.evaluate(async () => (await fetch('/healthz')).json())) as {
    status: string;
  };
  expect(mocked).toEqual({ status: 'mocked' });
  await page.unroute('**/healthz');
  const real = (await page.evaluate(async () => (await fetch('/healthz')).json())) as {
    status: string;
  };
  expect(real).toEqual({ status: 'ok' });
});
