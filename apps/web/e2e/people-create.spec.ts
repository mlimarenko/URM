import { expect, test, type Page, type TestInfo } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

// Критерий выхода: администратор открывает «Люди», раскрывает форму создания,
// выбирает источник из списка и отправляет уникального человека.
//
// Стенд e2e без воркера. Источник `e2e-people-writable` имеет валидный
// config, действие `directory.create_user` в пакете провайдера и нерабочий
// endpoint: URM отвечает 202, заявка остаётся «ожидает», каталог не трогается.
// Источник `e2e-sync-source` не предлагается в форме; прямой POST к API
// возвращает 409. 403 и 400 подставляются перехватом.

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';
const CREATE_HEADING = 'Люди';
const CREATE_OPEN = 'Принять сотрудника';
const CREATE_SUBMIT = 'Создать';
const PENDING = 'Заявка принята, ждём подтверждения от источника…';
const ACCESS_ERROR = 'Недостаточно прав для создания сотрудников.';
const VALIDATION_ERROR = 'Источник отклонил данные. Проверьте имя, логин и адрес.';
const WRITABLE_SOURCE = 'e2e-people-writable';
const READONLY_SOURCE = 'e2e-sync-source';

interface CreateIdentity {
  login: string;
  surname: string;
}

function uniqueIdentity(): CreateIdentity {
  const suffix = Date.now().toString(36);
  return { login: `e2e-create-${suffix}`, surname: `Created-${suffix}` };
}

async function signIn(page: Page): Promise<void> {
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');
}

async function openCreateForm(
  page: Page,
  sourceName: string,
  identity: CreateIdentity,
): Promise<void> {
  await page.goto('/people');
  await expect(page.getByRole('heading', { name: CREATE_HEADING, exact: true })).toBeVisible();
  await page.getByRole('button', { name: CREATE_OPEN, exact: true }).click();
  // Ждём список: до загрузки источников выбрать вариант нельзя.
  await page.getByRole('combobox', { name: 'Источник' }).click();
  await page.getByRole('option', { name: new RegExp(sourceName) }).click();
  await page.getByLabel('Логин', { exact: true }).fill(identity.login);
  await page.getByLabel('Имя', { exact: true }).fill('E2E');
  await page.getByLabel('Фамилия', { exact: true }).fill(identity.surname);
  await page.getByLabel('Почта', { exact: true }).fill(`${identity.login}@example.org`);
}

function waitForCreatePost(page: Page) {
  return page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' && new URL(response.url()).pathname === '/api/people',
  );
}

async function interceptCreatePost(page: Page, status: number, body: string): Promise<void> {
  await page.route(
    (url) => url.pathname === '/api/people',
    async (route) => {
      if (route.request().method() !== 'POST') return route.continue();
      await route.fulfill({
        status,
        contentType: status === 202 ? 'application/json' : 'text/plain; charset=utf-8',
        body,
      });
    },
  );
}

test('настоящая заявка принята, человек ещё не появился в списке', async ({
  page,
}, testInfo: TestInfo) => {
  await signIn(page);
  const identity = uniqueIdentity();
  await openCreateForm(page, WRITABLE_SOURCE, identity);
  const writable = await page.request.get(`/api/sources/${WRITABLE_SOURCE}`);
  expect(writable.status()).toBe(200);
  expect((await writable.json()).can_create_person).toBe(true);

  const responsePromise = waitForCreatePost(page);
  await page.getByRole('button', { name: CREATE_SUBMIT, exact: true }).click();
  expect((await responsePromise).status()).toBe(202);

  const pending = page.getByText(PENDING);
  await expect(pending).toBeVisible();
  // Никакого полусостояния: воркера нет, человека в списке ещё нет.
  await expect(page.getByRole('link', { name: new RegExp(identity.surname) })).toHaveCount(0);
  await page.screenshot({ path: testInfo.outputPath('people-create-pending.png'), fullPage: true });
});

test('источник только для чтения отвечает настоящим 409', async ({ page }) => {
  await signIn(page);
  const identity = uniqueIdentity();
  await page.goto('/people');
  await page.getByRole('button', { name: CREATE_OPEN, exact: true }).click();
  await page.getByRole('combobox', { name: 'Источник' }).click();
  await expect(page.getByRole('option', { name: new RegExp(WRITABLE_SOURCE) })).toBeVisible();
  await expect(page.getByRole('option', { name: new RegExp(READONLY_SOURCE) })).toHaveCount(0);
  await page.keyboard.press('Escape');

  const readonly = await page.request.get(`/api/sources/${READONLY_SOURCE}`);
  expect(readonly.status()).toBe(200);
  expect((await readonly.json()).can_create_person).toBe(false);
  // Проверяем границу API отдельно: недоступный в UI источник не должен
  // приниматься при прямом запросе. API отвергает его до вставки заявки.
  const response = await page.request.post('/api/people', {
    data: {
      source_name: READONLY_SOURCE,
      login: identity.login,
      given_name: 'E2E',
      surname: identity.surname,
      mail: `${identity.login}@example.org`,
    },
  });
  expect(response.status()).toBe(409);
  expect(await response.text()).toContain('source cannot create a person');
  const people = await page.request.get(`/api/people?q=${encodeURIComponent(identity.surname)}`);
  expect(people.status()).toBe(200);
  expect((await people.json()).total).toBe(0);
});

test('403 показывает, что нет права создавать людей', async ({ page }) => {
  await signIn(page);
  const identity = uniqueIdentity();
  await interceptCreatePost(page, 403, 'permission denied');

  await openCreateForm(page, WRITABLE_SOURCE, identity);
  await page.getByRole('button', { name: CREATE_SUBMIT, exact: true }).click();

  const alert = page.getByRole('dialog').getByRole('alert');
  await expect(alert).toContainText(ACCESS_ERROR);
  await expect(page.getByText('permission denied')).toHaveCount(0);
});

test('400 показывает сообщение проверки, а не текст сервера', async ({ page }) => {
  await signIn(page);
  const identity = uniqueIdentity();
  await interceptCreatePost(page, 400, 'source_name must not be empty');

  await openCreateForm(page, WRITABLE_SOURCE, identity);
  await page.getByRole('button', { name: CREATE_SUBMIT, exact: true }).click();

  const alert = page.getByRole('dialog').getByRole('alert');
  await expect(alert).toContainText(VALIDATION_ERROR);
  await expect(page.getByText('source_name must not be empty')).toHaveCount(0);
});
