import { expect, test, type Page } from '@playwright/test';
import type {
  AccessEntry,
  AccessGrantReportItem,
  ApiTokenSummary,
  Me,
  RunSummary,
} from '../src/api';
import { MANAGED_GRANT, OBSERVED_ACCESS } from '../src/test/access-fixtures';
import { mockBranding } from './branding-fixtures';
import { mockAuth } from './auth-fixtures';

const LONG_NAME =
  'E2EAdministratorWithAVeryLongUnbrokenDisplayNameThatCannotWrapAtAllAcrossTheHeader';
const LONG_DN =
  'uid=e2e-person-25,ou=people,ou=very-long-organisational-unit-name,dc=example,dc=internal';
const LONG_SOURCE =
  'directory-source-with-a-very-long-unbroken-name-that-overflows-the-narrow-viewport';
const WIDE_PERSON = 'E2EPersonWithAnExtremelyLongUnbrokenDisplayName'.repeat(5);
const LONG_SECOND_NAME = 'E2EPersonWithAnUnbrokenNameThatStretchesTheList'.repeat(3);
const SOURCE_ID = '11111111-1111-4111-8111-111111111111';
const PROFILE: Me = {
  subject: 'e2e-long-name',
  display_name: LONG_NAME,
  role: 'urm-admin',
  permissions: [
    'people.read',
    'people.create',
    'people.manage',
    'sources.manage',
    'access.read',
    'access.manage',
    'runs.start',
  ],
};
const SOURCE = {
  id: SOURCE_ID,
  name: LONG_SOURCE,
  kind: 'directory.ldap',
  config: {},
  can_create_person: true,
  sync_requested_at: null,
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
};
const PERSON = {
  id: 'p-1',
  display_name: WIDE_PERSON,
  primary_source_id: SOURCE_ID,
  primary_source_name: LONG_SOURCE,
  created_at: '2026-01-01T00:00:00Z',
  retirement: null,
  accounts: [
    {
      id: 'a-1',
      source_id: SOURCE_ID,
      source_name: LONG_SOURCE,
      external_id: LONG_DN,
      attributes: { displayName: WIDE_PERSON },
      capabilities: null,
      management_available: true,
      absent_since: null,
      groups: [{ id: 'g-1', external_id: `CN=LongGroup,${LONG_DN}` }],
    },
  ],
};
const PEOPLE = {
  items: [
    {
      id: 'p-1',
      display_name: WIDE_PERSON,
      primary_source_id: SOURCE_ID,
      primary_source_name: LONG_SOURCE,
      created_at: PERSON.created_at,
      retired_at: null,
    },
    {
      id: 'p-2',
      display_name: LONG_SECOND_NAME,
      primary_source_id: SOURCE_ID,
      primary_source_name: LONG_SOURCE,
      created_at: PERSON.created_at,
      retired_at: null,
    },
  ],
  total: 2,
  limit: 25,
  offset: 0,
};

function failedRun(): RunSummary {
  return {
    id: 'risk-failed-run',
    workflow_type: 'template.run',
    template_name: 'Risk fixture',
    template_revision: 1,
    template_run_request_id: 'risk-request',
    schedule_id: null,
    is_dry_run: false,
    source_id: null,
    source_name: null,
    status: 'failed',
    started_at: new Date(Date.now() - 60_000).toISOString(),
    finished_at: new Date(Date.now() - 30_000).toISOString(),
    error: null,
    cancel_requested_at: null,
    cancel_requested_by: null,
    temporal_workflow_id: 'risk-failed-run',
    temporal_run_id: 'risk-fixture-run',
    payload_cleaned_at: null,
    payload_cleanup_available: true,
    payload_cleanup_unavailable_reason: null,
  };
}

async function mockApi(page: Page) {
  await page.route(
    (url) => url.pathname === '/version',
    (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          name: 'urm',
          version: 'test',
          revision: 'test',
          built_at: '2026-01-01T00:00:00Z',
        }),
      }),
  );
  await page.route(
    (url) => url.pathname.startsWith('/api/'),
    async (route) => {
      const path = new URL(route.request().url()).pathname;
      let result: unknown;
      if (path === '/api/auth/me') result = PROFILE;
      else if (path === '/api/people') result = PEOPLE;
      else if (path === '/api/people/p-1') result = PERSON;
      else if (path === '/api/sources') result = [SOURCE];
      else if (path === '/api/templates') result = { items: [], total: 0, limit: 100, offset: 0 };
      else if (path === '/api/access')
        result = {
          items: [
            {
              ...OBSERVED_ACCESS,
              id: 'a-1:posix-group',
              person_id: 'p-1',
              person_name: WIDE_PERSON,
              account_id: 'a-1',
              account_name: LONG_NAME,
              account_external_id: LONG_DN,
              source_id: SOURCE_ID,
              source_name: LONG_SOURCE,
              group_id: 'posix-group',
              group_name: 'POSIX',
              group_external_id: `cn=POSIX,${LONG_DN}`,
              management_available: false,
              management_unavailable_reason:
                'the group is a POSIX group; URM reads its membership read-only',
              grant: null,
              active_grant_count: 0,
            } satisfies AccessEntry,
          ],
          total: 1,
          limit: 25,
          offset: 0,
          sources: [{ id: SOURCE_ID, name: LONG_SOURCE }],
        };
      else if (path === '/api/people/p-1/grants')
        result = { items: [], total: 0, limit: 50, offset: 0 };
      else if (path === `/api/sources/${LONG_SOURCE}/groups`)
        result = {
          items: [
            {
              id: 'g-1',
              source_id: SOURCE_ID,
              source_name: LONG_SOURCE,
              external_id: `CN=LongGroup,${LONG_DN}`,
              display_name: 'LongGroup',
              members_count: 1,
              management_available: true,
              management_unavailable_reason: null,
            },
            {
              id: 'posix-group',
              source_id: SOURCE_ID,
              source_name: LONG_SOURCE,
              external_id: `cn=POSIX,${LONG_DN}`,
              display_name: 'POSIX',
              members_count: 0,
              management_available: false,
              management_unavailable_reason:
                'the group is a POSIX group; URM reads its membership read-only',
            },
          ],
          total: 2,
          limit: 20,
          offset: 0,
        };
      else return route.fulfill({ status: 404, contentType: 'text/plain', body: 'not found' });
      return route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(result),
      });
    },
  );
  await mockBranding(page);
  await mockAuth(page);
}

async function mockOverviewRisk(
  page: Page,
  deadAccounts: number,
  grants: readonly AccessGrantReportItem[],
  runs: readonly RunSummary[] = [],
) {
  const responses: Record<string, unknown> = {
    '/api/auth/me': {
      ...PROFILE,
      permissions: [...PROFILE.permissions, 'audit.read', 'runs.read'],
    },
    '/api/reports/dead-accounts': { items: [], total: deadAccounts },
    '/api/reports/access-grants': { items: grants, total: grants.length },
    '/api/runs': { items: runs, total: runs.length, limit: 40, offset: 0 },
  };
  await page.route(
    (url) => Object.hasOwn(responses, url.pathname),
    (route) =>
      route.fulfill({
        contentType: 'application/json',
        body: JSON.stringify(responses[new URL(route.request().url()).pathname]),
      }),
  );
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

for (const theme of ['light', 'dark'] as const) {
  test.describe(`long identity and directory data, ${theme}`, () => {
    test.beforeEach(async ({ page }) => {
      await page.addInitScript((value) => localStorage.setItem('urm.theme', value), theme);
      await mockApi(page);
    });

    test('shell actions stay reachable with 200% text', async ({ page }, info) => {
      if (info.project.name === 'narrow') await page.setViewportSize({ width: 320, height: 500 });
      await page.route(
        (url) => url.pathname === '/api/auth/me',
        (route) =>
          route.fulfill({
            json: { ...PROFILE, permissions: [...PROFILE.permissions, 'templates.publish'] },
          }),
      );
      await page.route(
        (url) => url.pathname === '/api/telemetry/config',
        (route) => route.fulfill({ json: { enabled: false } }),
      );
      await page.goto('/processes');
      await page.addStyleTag({ content: 'html { font-size: 200% !important; }' });

      const header = page.getByRole('banner');
      for (const button of await header.getByRole('button').all()) {
        await expect(button).toBeInViewport({ ratio: 1 });
      }
      const search = header.getByRole('button', { name: /^Поиск/u });
      await search.focus();
      await page.keyboard.press('Enter');
      await expect(page.getByRole('dialog')).toBeVisible();
      await page.keyboard.press('Escape');
      await expect(search).toBeFocused();
      await expectNoPageOverflow(page);
      await page.screenshot({ path: info.outputPath('shell-at-200-percent.png') });
    });

    test('API-token table keeps horizontal scrolling inside the viewport', async ({
      page,
    }, info) => {
      await page.route(
        (url) => url.pathname === '/api/telemetry/config',
        (route) => route.fulfill({ json: { enabled: false } }),
      );
      await page.route(
        (url) => url.pathname === '/api/auth/me',
        (route) =>
          route.fulfill({
            json: { ...PROFILE, permissions: [...PROFILE.permissions, 'settings.manage'] },
          }),
      );
      await page.route(
        (url) => url.pathname === '/api/tokens',
        (route) =>
          route.fulfill({
            json: [
              {
                id: '22222222-2222-4222-8222-222222222222',
                name: 'Automation',
                permissions: ['people.read'],
                created_at: '2026-01-01T00:00:00Z',
                expires_at: null,
                revoked_at: null,
                last_used_at: null,
              } satisfies ApiTokenSummary,
            ],
          }),
      );
      await page.goto('/settings');
      await page.getByRole('tab', { name: 'API-токены', exact: true }).click();
      const table = page.getByRole('table', { name: 'API-токены', exact: true });
      await expect(table.getByRole('cell').getByText('Automation', { exact: true })).toBeVisible();
      const scrollFrame = table.locator('..');
      const widths = await scrollFrame.evaluate((element) => ({
        frame: element.getBoundingClientRect().width,
        parent: element.parentElement?.clientWidth ?? 0,
        content: element.scrollWidth,
        client: element.clientWidth,
      }));
      await page.screenshot({ path: info.outputPath('api-tokens-viewport.png'), fullPage: true });
      expect(widths.frame, JSON.stringify(widths)).toBeLessThanOrEqual(widths.parent + 1);
      await expectNoPageOverflow(page);
      if (page.viewportSize()?.width === 390) {
        expect(widths.content).toBeGreaterThan(widths.client);
        await scrollFrame.focus();
        await page.keyboard.press('ArrowRight');
        await expect
          .poll(() => scrollFrame.evaluate((element) => element.scrollLeft))
          .toBeGreaterThan(0);
      }
    });

    test('list and detail occupy the viewport without overlaying each other', async ({ page }) => {
      await page.goto('/people');
      await expect(page.getByRole('link', { name: new RegExp(WIDE_PERSON) })).toBeVisible();
      await expectNoPageOverflow(page);
      await page.getByRole('link', { name: new RegExp(WIDE_PERSON) }).click();
      await expect(page.getByRole('heading', { name: WIDE_PERSON, level: 1 })).toBeVisible();
      await expect(page.getByRole('table', { name: 'Люди', exact: true })).toHaveCount(0);
      await expectNoPageOverflow(page);
      if (page.viewportSize()?.width === 390) {
        await page.getByRole('button', { name: 'Открыть навигацию' }).click();
        await expect(page.getByRole('dialog').getByRole('navigation')).toBeVisible();
        await expectNoPageOverflow(page);
        await page.keyboard.press('Escape');
        await page.getByRole('button', { name: LONG_NAME }).click();
        await expect(page.getByRole('menuitem', { name: 'Выйти' })).toBeVisible();
        await expectNoPageOverflow(page);
        await expect(
          page.getByRole('menuitem', { name: /Включить (светлую|тёмную) тему/ }),
        ).toBeVisible();
        await expect(page.getByRole('menuitemradio', { name: 'Русский' })).toBeChecked();
        await page.keyboard.press('Escape');
        await expectNoPageOverflow(page);
      }
    });

    test('unsupported POSIX membership stays read-only without managed mutation', async ({
      page,
    }, testInfo) => {
      const writes: string[] = [];
      page.on('request', (request) => {
        if (!['GET', 'HEAD'].includes(request.method()))
          writes.push(new URL(request.url()).pathname);
      });
      await page.goto('/people/p-1');
      const group = page.locator('[data-entity-id="a-1:posix-group"]');
      await expect(group.getByRole('heading', { name: 'POSIX', exact: true })).toBeVisible();
      const detailsButton = group.getByRole('button', {
        name: 'Подробности: POSIX',
        exact: true,
      });
      await detailsButton.click();
      const detailsId = await detailsButton.getAttribute('aria-controls');
      expect(detailsId).not.toBeNull();
      const details = page.locator(`[id="${detailsId ?? ''}"]`);
      await expect(details.getByText('Только чтение', { exact: true })).toBeVisible();
      await expect(
        details.getByText(
          'Эта группа POSIX доступна только для просмотра. Измените состав в каталоге.',
          { exact: true },
        ),
      ).toBeVisible();
      await expect(details.getByText('Срок неизвестен')).toHaveCount(0);
      await expect(details.getByText('бессрочно')).toHaveCount(0);
      await expect(group.getByRole('button', { name: /^Действия:/ })).toHaveCount(0);
      await expect(details.getByRole('button', { name: /^Действия:/ })).toHaveCount(0);
      await expect(details.getByRole('button', { name: /^Процесс для/ })).toHaveCount(0);
      await expect(
        page.getByRole('button', { name: 'Взять под управление', exact: true }),
      ).toHaveCount(0);
      await details.getByText('Технические сведения', { exact: true }).click();
      await expect(details.getByText(`cn=POSIX,${LONG_DN}`, { exact: true })).toBeVisible();
      const sizes = await details.evaluate((element) => ({
        width: element.clientWidth,
        content: element.scrollWidth,
      }));
      expect(sizes.content).toBeLessThanOrEqual(sizes.width);
      await expectNoPageOverflow(page);
      const screenshot = testInfo.outputPath('posix-readonly-picker.png');
      await page.screenshot({ path: screenshot, fullPage: true, animations: 'disabled' });
      await testInfo.attach('posix-readonly-picker', {
        path: screenshot,
        contentType: 'image/png',
      });
      await page.getByRole('button', { name: 'Запустить процесс', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: 'Запустить процесс', exact: true });
      await expect(
        dialog.getByText(
          'Нет опубликованных процессов. Автор должен настроить и опубликовать процесс.',
        ),
      ).toBeVisible();
      await page.keyboard.press('Escape');
      await expect(dialog).not.toBeVisible();
      expect(writes).toEqual([]);
    });

    test('both inactive account links preserve the count and exclude missing login dates', async ({
      page,
    }) => {
      await mockOverviewRisk(page, 0, []);
      await page.route('**/api/reports/dead-accounts?*', (route) => {
        const params = new URL(route.request().url()).searchParams;
        const rows = ['2020-01-01T00:00:00Z', null].map((last_login_at, index) => ({
          account_id: String(index),
          login: `user-${index}`,
          source_name: 'Directory',
          external_id: `account-${index}`,
          last_login_at,
          never_logged_in: !last_login_at,
          days_inactive: last_login_at ? 180 : null,
        }));
        const items = rows.filter(
          (row) => row.last_login_at || params.get('never_logged_in') !== 'false',
        );
        return route.fulfill({ json: { items, total: items.length } });
      });
      for (const name of ['Открыть отчёт по учётным записям', 'Неактивные учётные записи 1']) {
        await page.goto('/');
        await expect(page.getByText('Без входа 90 дней и дольше: 1')).toBeVisible();
        await page.getByRole('link', { name, exact: true }).click();
        await expect(page.getByText('Найдено 1', { exact: true })).toBeVisible();
        await expect(page.locator('tbody tr[data-entity-id]')).toHaveCount(1);
        await page
          .getByRole('checkbox', { name: 'Включить учётные записи без даты входа' })
          .check();
        await expect(page.getByText('Найдено 2', { exact: true })).toBeVisible();
        await expect(page.getByText('дата входа не сообщена')).toBeVisible();
      }
    });

    for (const window of ['day', 'page'] as const) {
      test(`both failure links retain the overview ${window} window`, async ({ page }) => {
        await mockOverviewRisk(page, 0, []);
        const recent = { ...failedRun(), template_name: 'Recent failure' };
        const outside = {
          ...failedRun(),
          id: 'outside',
          template_name: 'Outside window',
          started_at: new Date(
            Date.now() - (window === 'day' ? 25 * 3600000 : 3600000),
          ).toISOString(),
        };
        const successes = Array.from({ length: window === 'page' ? 39 : 1 }, (_, i) => ({
          ...failedRun(),
          id: `ok-${i}`,
          status: 'succeeded',
        }));
        await page.route('**/api/runs?*', (route) => {
          const query = new URL(route.request().url()).searchParams;
          const all = [recent, ...successes, outside].filter(
            (run) => !query.has('status') || run.status === query.get('status'),
          );
          return route.fulfill({
            json: { items: all.slice(0, Number(query.get('limit'))), total: all.length },
          });
        });
        for (const name of [
          'Открыть сбои запусков',
          window === 'day' ? 'Сбои запусков за 24 ч 1' : 'Сбои среди последних 40 запусков 1',
        ]) {
          await page.goto('/');
          await page.getByRole('link', { name, exact: true }).click();
          await expect(page.getByText('Recent failure', { exact: true })).toBeVisible();
          await expect(page.locator('tbody tr[data-entity-id]')).toHaveCount(1);
          await expect(page.getByText('Outside window')).toHaveCount(0);
          await page.reload();
          await expect(page.locator('tbody tr[data-entity-id]')).toHaveCount(1);
          await page.getByRole('link', { name: 'Все сбои за всё время' }).click();
          await expect(page.getByText('Outside window', { exact: true })).toBeVisible();
          await expect(page.locator('tbody tr[data-entity-id]')).toHaveCount(2);
        }
      });
    }

    test('overview keeps long risk details inside the viewport', async ({ page }) => {
      await mockOverviewRisk(page, 0, [
        {
          ...MANAGED_GRANT,
          id: 'grant-1',
          person_id: 'p-1',
          person_name: WIDE_PERSON,
          account_external_id: LONG_DN,
          login: LONG_NAME,
          group_external_id: LONG_DN.repeat(3),
          source_name: LONG_SOURCE,
          expires_at: '2026-01-01T00:00:00Z',
          state: 'active',
          apply_state: 'applied',
        } satisfies AccessGrantReportItem,
      ]);
      await page.goto('/');
      await expect(page.getByRole('heading', { name: WIDE_PERSON, level: 2 })).toBeVisible();
      await expectNoPageOverflow(page);
      await page.setViewportSize({ width: 320, height: 844 });
      await expectNoPageOverflow(page);
      await page.setViewportSize({ width: 320, height: 480 });
      const footer = page.getByRole('contentinfo');
      await expect(footer).toBeInViewport({ ratio: 1 });
      const main = page.getByRole('main');
      expect(
        await main.evaluate((element) => {
          element.scrollTop = element.scrollHeight;
          return element.scrollTop;
        }),
      ).toBeGreaterThan(0);
      await expect(footer).toBeInViewport({ ratio: 1 });
    });

    for (const kind of ['dead-accounts', 'failed-runs'] as const) {
      test(`overview ${kind} action wraps and stays inside its card`, async ({ page }, info) => {
        const writes: string[] = [];
        page.on('request', (request) => {
          if (!['GET', 'HEAD'].includes(request.method())) writes.push(request.method());
        });
        await mockOverviewRisk(
          page,
          kind === 'dead-accounts' ? 2 : 0,
          [],
          kind === 'failed-runs' ? [failedRun()] : [],
        );
        await page.goto('/');
        const name =
          kind === 'dead-accounts' ? 'Открыть отчёт по учётным записям' : 'Открыть сбои запусков';
        const action = page.getByRole('link', { name, exact: true });
        await expect(action).toBeVisible();
        await expect(action).toHaveAttribute(
          'href',
          kind === 'dead-accounts'
            ? '/reports?report=inactive'
            : '/runs?status=failed&window=overview',
        );
        for (const width of [1440, 390, 320]) {
          await page.setViewportSize({ width, height: width === 1440 ? 1000 : 844 });
          await expectNoPageOverflow(page);
          const bounds = await action.evaluate((element) => ({
            action: element.getBoundingClientRect().toJSON(),
            card: element.closest('.bg-card')?.getBoundingClientRect().toJSON(),
          }));
          expect(bounds.card).toBeDefined();
          expect(bounds.action.right).toBeLessThanOrEqual(bounds.card?.right ?? 0);
          expect(bounds.action.left).toBeGreaterThanOrEqual(bounds.card?.left ?? 0);
          await page.screenshot({
            path: info.outputPath(`${kind}-${width}-${theme}.png`),
            fullPage: true,
            animations: 'disabled',
          });
        }
        expect(writes).toEqual([]);
      });
    }

    test('access inventory and process picker keep long DN and names inside the viewport', async ({
      page,
    }, info) => {
      await page.goto('/people/p-1');
      await expect(page.getByRole('heading', { name: WIDE_PERSON, level: 1 })).toBeVisible();
      const toggle = page.getByRole('button', { name: 'Подробности: POSIX', exact: true });
      await toggle.click();
      const details = page.locator(`[id="${await toggle.getAttribute('aria-controls')}"]`);
      await details.getByText('Технические сведения', { exact: true }).click();
      await expect(page.getByText(`cn=POSIX,${LONG_DN}`, { exact: true })).toBeVisible();
      await expectNoPageOverflow(page);
      await page.getByRole('button', { name: 'Запустить процесс', exact: true }).click();
      await expect(
        page.getByRole('dialog', { name: 'Запустить процесс', exact: true }),
      ).toBeVisible();
      await expectNoPageOverflow(page);
      await page.screenshot({
        path: info.outputPath(`process-picker-${theme}.png`),
        fullPage: true,
        animations: 'disabled',
      });
    });

    test('source choice with an unbroken name never stretches the document', async ({ page }) => {
      await page.goto('/people');
      await page.getByRole('button', { name: 'Принять сотрудника' }).click();
      await page.getByRole('combobox', { name: 'Источник' }).click();
      await expect(page.getByRole('option', { name: new RegExp(LONG_SOURCE) })).toBeVisible();
      await expectNoPageOverflow(page);
    });
  });
}

test.describe('desktop 1440', () => {
  test.use({ viewport: { width: 1440, height: 1000 } });
  test('long person data still fits the page', async ({ page }) => {
    await mockApi(page);
    await page.goto('/people/p-1');
    await expect(page.getByRole('heading', { name: WIDE_PERSON, level: 1 })).toBeVisible();
    await expectNoPageOverflow(page);
  });
});
