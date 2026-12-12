import { expect, test, type Locator, type Page } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';

// Exit criterion, driven through the Settings UI rather than
// direct API calls: a group→role mapping changed on the Settings page
// applies to the *next* login of that group — no urm-api restart, no direct
// database write. `e2e-guest`/`guests` (setup-realm.mjs) is a dedicated
// third fixture so this spec's own group_role_mapping churn never collides
// with oidc-login.spec.ts's own admin/viewer assertions.
//
// `PUT /api/settings/group-role-mappings` still replaces the whole
// collection, and Playwright still runs this spec concurrently
// across two viewport projects (playwright.config.ts: fullyParallel)
// against one backend. `SettingsPage` loads every current row before it
// lets you touch anything, and its Save button submits every row it is
// holding — so as long as this spec only ever adds or edits the
// `guests` row and never removes or renames any other row, each
// project's full-replace carries the other project's untouched rows
// forward instead of erasing them. Both projects want the same
// `guests` → `urm-operator` end state, so whichever save lands last still
// produces that state rather than a race.

const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';
const GUEST_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_GUEST_PASSWORD ?? '';

const GROUP_LABEL = /^Группа SSO, строка/;
const ROLE_LABEL = /^Роль URM, строка/;
const LOGOUT_LABEL = 'Выйти';
const SAVE_LABEL = 'Сохранить';
const ADD_ROW_LABEL = 'Добавить';
const SAVED_LABEL = 'Соответствия сохранены';

const TARGET_GROUP = 'guests';
const TARGET_ROLE = 'urm-operator';

/** Finds the settings table row whose group-name input currently holds
 * `groupName`, or `null` if no such row is rendered. A row's identity lives
 * in its `Input`'s live DOM value, which React never reflects back onto the
 * `value` attribute for a controlled input — so this walks rendered rows
 * and reads `inputValue()` instead of matching a `[value=...]` selector. */
async function findGroupRow(page: Page, groupName: string): Promise<Locator | null> {
  const rows = page.locator('tbody tr');
  const count = await rows.count();
  for (let index = 0; index < count; index += 1) {
    const row = rows.nth(index);
    const groupInput = row.getByRole('textbox', { name: GROUP_LABEL });
    // The header row is a `[data-slot="table-row"]` too, but has no textbox.
    if ((await groupInput.count()) === 0) continue;
    if ((await groupInput.inputValue()) === groupName) return row;
  }
  return null;
}

test('маппинг группы, изменённый в настройках, применяется к следующему входу без рестарта', async ({
  page,
}) => {
  // CI serves the SPA from http://api:8080 (not a secure context): Web Crypto
  // randomUUID is unavailable there even though localhost tests provide it.
  await page.addInitScript(() => {
    if (location.pathname === '/settings')
      Object.defineProperty(window.crypto, 'randomUUID', { value: undefined, configurable: true });
  });
  const adminCallback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
  expect(adminCallback.status()).toBe(303);
  await page.waitForURL('**/');

  const logoutButton = page.getByRole('menuitem', { name: LOGOUT_LABEL });
  const meResponse = await page.request.get('/api/auth/me');
  const adminProfile = (await meResponse.json()) as { display_name: string };
  await expect(
    page.getByRole('banner').getByRole('button', { name: adminProfile.display_name }),
  ).toBeVisible();

  await page.goto('/settings');
  await expect(page.getByRole('table')).toBeVisible();

  let guestRow = await findGroupRow(page, TARGET_GROUP);
  if (guestRow === null) {
    await page.getByRole('button', { name: ADD_ROW_LABEL }).click();
    guestRow = page.locator('tbody tr').last();
    await guestRow.getByRole('textbox', { name: GROUP_LABEL }).fill(TARGET_GROUP);
  }
  await guestRow.getByRole('combobox', { name: ROLE_LABEL }).click();
  await page.getByRole('option', { name: 'Оператор' }).click();
  const saveButton = page.getByRole('button', { name: SAVE_LABEL });
  if (await saveButton.isEnabled()) {
    await saveButton.click();
    await expect(page.getByText(SAVED_LABEL)).toBeVisible();
  }

  const savedRow = await findGroupRow(page, TARGET_GROUP);
  if (savedRow === null) throw new Error('expected the saved guests row to still render');
  await expect(savedRow.getByRole('combobox', { name: ROLE_LABEL })).toContainText('Оператор');

  await page.reload();
  // `findGroupRow` reads whatever rows exist at that moment, so without this
  // wait a slow reload would search an empty table and report the row as
  // missing — a flake indistinguishable from the mapping not persisting.
  await expect(page.getByRole('table')).toBeVisible();
  const reloadedRow = await findGroupRow(page, TARGET_GROUP);
  if (reloadedRow === null) throw new Error('guests row did not survive a reload');
  await expect(reloadedRow.getByRole('combobox', { name: ROLE_LABEL })).toContainText('Оператор');

  await page.getByRole('banner').getByRole('button', { name: adminProfile.display_name }).click();
  await logoutButton.click();
  // `handleLogout` awaits the logout request and only then clears the
  // profile that renders this button, so waiting for it to disappear also
  // waits for the POST to have completed server-side.
  await expect(logoutButton).toBeHidden();
  // Ends urm-api's own session, but not Keycloak's SSO cookie (scoped to
  // `/realms/urm/`, separate from urm-api's) — left alone, the next
  // `/api/auth/login` would silently re-approve e2e-admin via SSO instead of
  // showing e2e-guest a login form at all. Clearing every cookie forces a
  // genuinely fresh authorization_code flow, same as a different person in a
  // different browser.
  await page.context().clearCookies();

  const guestCallback = await signInAtKeycloak(page, 'e2e-guest', GUEST_PASSWORD);
  expect(guestCallback.status()).toBe(303);
  await page.waitForURL('**/');

  const me = await page.request.get('/api/auth/me');
  expect(me.status()).toBe(200);
  const body = (await me.json()) as { role: string };
  expect(body.role).toBe(TARGET_ROLE);
});
