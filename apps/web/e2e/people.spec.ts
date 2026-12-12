import { expect, test } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

// Критерии выхода e2e за один проход: список с пагинацией
// (портал показывает 25 строк, seed-people.mjs сеет 26, чтобы вторая
// страница не была пустой), фильтр по source_id (people.rs: LEFT JOIN на
// account.source_id, а не person.primary_source_id — seed-people.mjs даёт
// "E2E Person 25" учётку в обоих источниках специально ради этой проверки),
// текстовый поиск, и карточка человека с честным capabilities=null для
// e2e.people.secondary («честность о возможностях»).
//
// UI показывает имена источников, а не их UUID. Проверка берёт UUID вторичной
// учётки из GET /api/people/{id} в том же авторизованном контексте и сравнивает
// с источником, выбранным через человекочитаемое имя в фильтре.

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';

test('люди: пагинация, фильтр по источнику, поиск, карточка человека', async ({
  page,
}, testInfo) => {
  const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(callback.status()).toBe(303);
  await page.waitForURL('**/');

  await page.goto('/people?q=E2E%20Person');
  await expect(page.getByRole('heading', { name: 'Люди' })).toBeVisible();

  const peopleLinks = page.getByRole('link', { name: /E2E Person \d\d/ });
  await expect(peopleLinks).toHaveCount(25);
  await expect(page.getByText('E2E Person 01', { exact: true })).toBeVisible();
  await expect(page.getByText('стр. 1 из 2')).toBeVisible();

  const prevButton = page.getByRole('button', { name: 'Назад' });
  const nextButton = page.getByRole('button', { name: 'Вперёд' });
  await expect(prevButton).toBeDisabled();
  await expect(nextButton).toBeEnabled();

  await page.screenshot({ path: testInfo.outputPath('people-list-page1.png'), fullPage: true });

  await nextButton.click();
  await expect(page).toHaveURL(/page=2/);
  await expect(page.getByText('стр. 2 из 2')).toBeVisible();
  await expect(prevButton).toBeEnabled();
  await expect(nextButton).toBeDisabled();
  await expect(peopleLinks).toHaveCount(1);
  await expect(page.getByText('E2E Person 26', { exact: true })).toBeVisible();
  await prevButton.click();
  await page.getByRole('link', { name: /E2E Person 25/ }).click();
  await expect(page.getByRole('heading', { name: 'E2E Person 25' })).toBeVisible();
  const personId = page.url().split('/people/')[1];
  if (!personId) throw new Error(`не удалось извлечь id человека из ${page.url()}`);

  await page.getByRole('heading', { name: 'Учётные записи', exact: true }).click();
  await expect(page.getByText('Управление доступно', { exact: true })).toBeVisible();
  await expect(page.getByText(/Управление в этой системе недоступно/)).toBeVisible();
  await page.screenshot({ path: testInfo.outputPath('people-detail.png'), fullPage: true });

  const detailResponse = await page.request.get(`/api/people/${personId}`);
  expect(detailResponse.status()).toBe(200);
  const detail = (await detailResponse.json()) as {
    accounts: { source_id: string; source_name: string }[];
  };
  const secondaryAccount = detail.accounts.find(
    (account) => account.source_name === 'e2e.people.secondary',
  );
  if (!secondaryAccount) {
    throw new Error('в учётных записях E2E Person 25 нет учётки e2e.people.secondary');
  }
  const secondarySourceId = secondaryAccount.source_id;
  const sourceResponse = await page.request.get('/api/sources/e2e.people.secondary');
  expect(sourceResponse.status()).toBe(200);
  expect(((await sourceResponse.json()) as { id: string }).id).toBe(secondarySourceId);

  await page.getByRole('link', { name: 'К списку' }).click();
  await expect(page.getByRole('heading', { name: 'Люди' })).toBeVisible();

  await page.getByRole('combobox', { name: 'Все источники' }).click();
  await page.getByRole('option', { name: 'e2e.people.secondary' }).click();
  await expect(page).toHaveURL(new RegExp(`source=${secondarySourceId}`));
  await expect(peopleLinks).toHaveCount(1);
  await expect(peopleLinks.first()).toContainText('E2E Person 25');

  // source_id фильтрует по наличию учётки в источнике, а не по основному
  // источнику человека: список сохраняет имя primary даже при фильтре secondary.
  await expect(peopleLinks.first()).toContainText('e2e.people.primary');

  await page.goto('/people');
  await page.getByPlaceholder('Имя или фамилия…').fill('E2E Person 02');
  await expect(peopleLinks).toHaveCount(1);
  await expect(peopleLinks.first()).toContainText('E2E Person 02');

  await peopleLinks.first().click();
  await expect(page.getByRole('heading', { name: 'E2E Person 02' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'e2e-people-admins' })).toBeVisible();
  await expect(page.getByText('Срок неизвестен')).toBeVisible();
});
