import { expect, test, type Page } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';
const DATABASE_URL = process.env.URM_API_DATABASE_URL ?? '';
const SOURCE = 'e2e-approval-source';

/** Включает согласование у отдельного источника и заводит его учётку-каталог. */
async function prepareSource(): Promise<void> {
  const { default: pg } = await import('pg');
  const client = new pg.Client({ connectionString: DATABASE_URL });
  await client.connect();
  try {
    // can_create_person сервер считает по валидной конфигурации провайдера и
    // allow_writes: берём форму сида e2e-people-writable и включаем согласование.
    await client.query(
      `insert into source (name, kind, config, requires_person_approval)
       values ($1, 'e2e.sources.generic', $2::jsonb, true)
       on conflict (name) do update
         set kind = excluded.kind,
             config = excluded.config,
             requires_person_approval = true`,
      [
        SOURCE,
        JSON.stringify({
          mode: 'write',
          labels: [],
          endpoint: 'https://directory.invalid',
          credential: 'e2e-sources-credential',
          retry_count: 0,
          allow_writes: true,
        }),
      ],
    );
  } finally {
    await client.end();
  }
}

async function dropSource(): Promise<void> {
  const { default: pg } = await import('pg');
  const client = new pg.Client({ connectionString: DATABASE_URL });
  await client.connect();
  try {
    await client.query('delete from person_request where source_name = $1', [SOURCE]);
    await client.query('delete from source where name = $1', [SOURCE]);
    await client.query('delete from person where display_name like $1', ['E2E Approval %']);
  } finally {
    await client.end();
  }
}

async function openRequests(page: Page) {
  await page.goto('/people?view=requests');
  await expect(page.getByRole('heading', { name: 'Люди', level: 1 })).toBeVisible();
}

test('согласование создания человека: заявка ждёт решения, одобрение и отклонение видны', async ({
  page,
}, info) => {
  // Проекты идут параллельно по одному каталогу: источник и заявки общие,
  // поэтому сценарий выполняется один раз.
  test.skip(info.project.name !== 'desktop', 'сценарий правит общий источник — один прогон'); // NOSONAR: сценарий общий для проекта, пропуск намеренный
  test.skip(!DATABASE_URL, 'нужен URM_API_DATABASE_URL стенда'); // NOSONAR: без базы стенда заявку не подготовить
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');
  await prepareSource();

  const name = `E2E Approval ${String(Date.now())}`;
  await page.goto('/people');
  await page.getByRole('button', { name: 'Принять сотрудника' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('combobox', { name: 'Источник' }).click();
  await page.getByRole('option', { name: new RegExp(SOURCE) }).click();
  await dialog.getByRole('textbox', { name: 'Имя' }).fill('E2E');
  await dialog.getByRole('textbox', { name: 'Фамилия' }).fill(name.split(' ').at(-1) ?? 'Approval');
  await dialog.getByRole('textbox', { name: 'Логин' }).fill(`e2e-approval-${String(Date.now())}`);
  await dialog.getByRole('textbox', { name: 'Почта' }).fill('e2e-approval@example.test');
  await dialog.getByRole('button', { name: /Создать/ }).click();

  // Заявка не уходит источнику: диалог объясняет ожидание и ведёт к списку заявок.
  await expect(dialog.getByText('Заявка ждёт согласования')).toBeVisible();
  await dialog.getByRole('link', { name: /Открыть заявки/ }).click();
  await expect(page).toHaveURL(/view=requests/);

  const pending = page.locator('[data-entity-id]').filter({ hasText: 'Ждёт согласования' }).first();
  await expect(pending).toBeVisible();

  // Одобрение: состояние меняется, заявка уходит источнику.
  await pending.getByRole('button', { name: 'Одобрить' }).click();
  await expect(
    page.locator('[data-entity-id]').filter({ hasText: 'Согласована' }).first(),
  ).toBeVisible();

  // Вторая заявка отклоняется с причиной.
  await page.goto('/people');
  await page.getByRole('button', { name: 'Принять сотрудника' }).click();
  const second = page.getByRole('dialog');
  await second.getByRole('combobox', { name: 'Источник' }).click();
  await page.getByRole('option', { name: new RegExp(SOURCE) }).click();
  await second.getByRole('textbox', { name: 'Имя' }).fill('E2E');
  await second.getByRole('textbox', { name: 'Фамилия' }).fill('Rejected');
  await second.getByRole('textbox', { name: 'Логин' }).fill(`e2e-rejected-${String(Date.now())}`);
  await second.getByRole('textbox', { name: 'Почта' }).fill('e2e-rejected@example.test');
  await second.getByRole('button', { name: /Создать/ }).click();
  await second.getByRole('link', { name: /Открыть заявки/ }).click();

  const toReject = page
    .locator('[data-entity-id]')
    .filter({ hasText: 'Ждёт согласования' })
    .filter({ hasText: 'e2e-rejected' })
    .first();
  await toReject.getByRole('button', { name: 'Отклонить' }).click();
  const rejectDialog = page.getByRole('dialog');
  const confirm = rejectDialog.getByRole('button', { name: 'Отклонить' });
  await expect(confirm).toBeDisabled();
  await rejectDialog.getByRole('textbox').fill('дубль заявки');
  await confirm.click();
  await expect(
    page.locator('[data-entity-id]').filter({ hasText: 'Отклонена' }).first(),
  ).toBeVisible();

  await dropSource();
});
