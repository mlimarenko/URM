import AxeBuilder from '@axe-core/playwright';
import { expect, test, type Page } from '@playwright/test';
import type { GrantNoticeDeliveryPage } from '../src/api';
import { ACCESS_PERSON, MANAGED_GRANT, OBSERVED_ACCESS } from '../src/test/access-fixtures';
import { mockAuth } from './auth-fixtures';
import { mockBranding } from './branding-fixtures';
import { WCAG_TAGS } from './accessibility-fixtures';

async function inventoryFixture(
  page: Page,
  theme: 'light' | 'dark',
  personName = ACCESS_PERSON.display_name,
  archivedPageStatus?: 200 | 500 | 403,
) {
  await page.addInitScript((mode) => localStorage.setItem('urm.theme', mode), theme);
  const entries = Array.from({ length: 18 }, (_, index) => ({
    ...OBSERVED_ACCESS,
    person_name: personName,
    id: `account:group-${index}`,
    group_id: `group-${index}`,
    group_name: `Developers ${index}`,
    group_external_id: `550e8400-e29b-41d4-a716-${String(index + 1).padStart(12, '0')}`,
    group_locator_dn: `cn=Developers ${index},ou=Groups,dc=example,dc=org`,
    grant: index === 0 && archivedPageStatus ? { ...MANAGED_GRANT, group_id: 'group-0' } : null,
    active_grant_count: index === 0 && archivedPageStatus ? 1 : 0,
  }));
  const person = {
    ...ACCESS_PERSON,
    display_name: personName,
    accounts: ACCESS_PERSON.accounts.map((account) => ({
      ...account,
      groups: entries.map((entry) => ({
        id: entry.group_id,
        external_id: entry.group_external_id,
        locator_dn: entry.group_locator_dn,
      })),
    })),
  };
  const posts: unknown[] = [];
  const noticeCursors: string[] = [];
  await page.route('**/version', (route) =>
    route.fulfill({
      json: { name: 'urm', version: 'test', revision: 'URM-155', built_at: '2026-10-02T00:00:00Z' },
    }),
  );
  await page.route(
    (url) => url.pathname.startsWith('/api/'),
    async (route) => {
      const url = new URL(route.request().url());
      if (url.pathname === '/api/telemetry/config')
        return route.fulfill({ json: { enabled: false } });
      if (url.pathname === '/api/auth/me')
        return route.fulfill({
          json: {
            subject: 'operator',
            display_name: 'Operator',
            role: 'urm-operator',
            permissions: [
              'people.read',
              'access.read',
              'access.manage',
              'audit.read',
              'runs.start',
              'templates.publish',
            ],
          },
        });
      if (url.pathname === '/api/people/person') return route.fulfill({ json: person });
      if (url.pathname === '/api/people/person/grants' || url.pathname === '/api/audit/events')
        return route.fulfill({ json: { items: [], total: 0, limit: 100, offset: 0 } });
      if (archivedPageStatus && url.pathname === '/api/people/person/grants/grant/notices') {
        if (url.searchParams.has('after')) {
          noticeCursors.push(url.searchParams.get('after') ?? '');
          expect(url.searchParams.get('after')).toBe('delivery-1999');
          if (archivedPageStatus === 200) {
            const tail: GrantNoticeDeliveryPage = {
              items: [
                {
                  id: 'historical-delivery',
                  window_id: 'previous-window',
                  stage_id: 'earlier',
                  recipient_key: 'holder',
                  mail_to: 'previous@example.test',
                  state: 'uncertain',
                  reason: null,
                  current: false,
                  created_at: '2026-10-01T00:00:00Z',
                  sent_at: null,
                },
              ],
            };
            return route.fulfill({ json: tail });
          }
          return route.fulfill({ status: archivedPageStatus, body: 'private backend diagnostic' });
        }
        const history: GrantNoticeDeliveryPage = {
          items: Array.from({ length: 2000 }, (_, index) => ({
            id: `delivery-${index}`,
            window_id: 'current-window',
            stage_id: 'earlier',
            recipient_key: 'holder',
            mail_to: 'current@example.test',
            state: 'sent',
            reason: null,
            current: true,
            created_at: '2026-10-01T00:00:00Z',
            sent_at: '2026-10-01T00:01:00Z',
          })),
        };
        return route.fulfill({ json: history });
      }
      if (url.pathname === '/api/access')
        return route.fulfill({
          json: {
            items: entries,
            total: 18,
            limit: 25,
            offset: 0,
            sources: [{ id: OBSERVED_ACCESS.source_id, name: OBSERVED_ACCESS.source_name }],
          },
        });
      if (route.request().method() !== 'GET')
        posts.push({ path: url.pathname, body: route.request().postDataJSON() });
      if (url.pathname === '/api/templates')
        return route.fulfill({ json: { items: [], total: 0, limit: 100, offset: 0 } });
      return route.fulfill({ status: 404, body: 'unknown fixture route' });
    },
  );
  await mockBranding(page);
  await mockAuth(page);
  return { posts, noticeCursors };
}

test('retired person with absent account retains immutable IDs and read-only access', async ({
  page,
}, info) => {
  await inventoryFixture(page, 'light');
  const absent = '2026-10-02T00:00:00Z';
  const account = ACCESS_PERSON.accounts[0];
  if (!account) throw new Error('Missing account fixture');
  await page.route('**/api/people/person', (route) =>
    route.fulfill({
      json: {
        ...ACCESS_PERSON,
        retirement: {
          retired_at: '2026-10-01T00:00:00Z',
          retired_by_principal_id: null,
          reason: null,
          offboarding: null,
        },
        accounts: [{ ...account, absent_since: absent, management_available: false }],
      },
    }),
  );
  await page.route('**/api/access?*', (route) =>
    route.fulfill({
      json: {
        items: [
          {
            ...OBSERVED_ACCESS,
            account_absent_since: absent,
            management_available: false,
          },
        ],
        total: 1,
        limit: 25,
        offset: 0,
        sources: [],
      },
    }),
  );
  await page.goto('/people/person');
  await expect(page.getByText(/уволен/)).toBeVisible();
  await expect(page.getByText(/нет в источнике с/)).toBeVisible();
  await expect(page.getByText('550e8400-e29b-41d4-a716-446655440001')).toBeHidden();
  await page.getByText('Технические сведения', { exact: true }).first().click();
  await expect(page.getByText('550e8400-e29b-41d4-a716-446655440001')).toBeVisible();
  await expect(page.getByText(/Locator DN: uid=a.example/)).toBeVisible();
  await page.getByRole('button', { name: 'Подробности: Developers', exact: true }).click();
  await expect(page.getByText('Только чтение')).toBeVisible();
  await expect(page.getByRole('button', { name: /^Действия:/ })).toHaveCount(0);
  const widths = await page.evaluate(() => ({
    viewport: document.documentElement.clientWidth,
    content: document.documentElement.scrollWidth,
  }));
  expect(widths.content).toBeLessThanOrEqual(widths.viewport);
  await page.screenshot({
    path: info.outputPath(`retired-absent-${info.project.name}.png`),
    fullPage: true,
    animations: 'disabled',
  });
  const back = page.getByRole('link', { name: 'К списку — Люди' });
  await back.focus();
  await expect(back).toBeFocused();
  await back.press('Enter');
  await expect(page).toHaveURL(/\/people$/);
});

for (const theme of ['light', 'dark'] as const) {
  test(`reports open all access and filter events by an inclusive period (${theme})`, async ({
    page,
  }, info) => {
    await inventoryFixture(page, theme);
    if (info.project.name === 'narrow') await page.setViewportSize({ width: 320, height: 820 });
    const request = page.waitForRequest((url) => url.url().includes('/api/access?'));
    await page.goto('/reports');
    expect(new URL((await request).url()).searchParams.get('view')).toBe('all');
    await expect(page.getByText('Developers 0', { exact: true }).first()).toBeVisible();
    await page.getByRole('button', { name: 'Без ограничения дат' }).click();
    const dialog = page.getByRole('dialog', { name: 'Выбрать даты' });
    await dialog.locator('input[type=date]').first().fill('2026-10-03');
    await dialog.locator('input[type=date]').last().fill('2026-10-02');
    await expect(dialog.getByRole('button', { name: 'Применить' })).toBeDisabled();
    await dialog.locator('input[type=date]').first().fill('2026-10-02');
    const filtered = page.waitForRequest(
      (r) => r.url().includes('/api/access?') && r.url().includes('filters'),
    );
    await dialog.getByRole('button', { name: 'Применить' }).click();
    expect(JSON.parse(new URL((await filtered).url()).searchParams.get('filters') ?? '{}')).toEqual(
      { observed: { from: '2026-10-02', to: '2026-10-02' } },
    );
    await page.getByRole('button', { name: 'События', exact: true }).click();
    await page.getByRole('button', { name: 'Без ограничения дат' }).click();
    const events = page.waitForRequest(
      (r) => r.url().includes('/api/audit/events?') && r.url().includes('filters'),
    );
    await dialog.getByRole('button', { name: 'Последние 7 дн.' }).click();
    const range = JSON.parse(
      new URL((await events).url()).searchParams.get('filters') ?? '{}',
    ).time;
    expect(Date.parse(range.to) - Date.parse(range.from)).toBe(6 * 86400000);
    await expect(page.getByRole('main')).toBeVisible();
    expect(await page.getByRole('main').evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(
      true,
    );
  });
  test(`long source filter labels remain readable and keyboard removable (${theme})`, async ({
    page,
  }, info) => {
    await inventoryFixture(page, theme);
    const prefix = 'Группа РегиональноеУправлениеПроизводственнойАвтоматизации';
    const west = `${prefix} Запад`;
    const east = `${prefix} Восток`;
    const sources = [
      { id: 'west', name: west },
      { id: 'east', name: east },
      ...Array.from({ length: 7 }, (_, index) => ({ id: `${index}`, name: `HQ ${index}` })),
    ];
    await page.route('**/api/access?*', (route) =>
      route.fulfill({ json: { items: [], total: 0, limit: 25, offset: 0, sources } }),
    );
    if (info.project.name === 'narrow') await page.setViewportSize({ width: 320, height: 844 });
    await page.goto('/reports?report=access&view=all');
    const trigger = page.getByRole('button', { name: 'Фильтр: Источник', exact: true });
    for (const scale of [100, 200]) {
      await page.evaluate((size) => {
        document.documentElement.style.fontSize = `${size}%`;
      }, scale);
      await trigger.click();
      const dialog = page.getByRole('dialog', { name: 'Фильтр: Источник' });
      for (const name of [west, east]) {
        const label = dialog.getByText(name, { exact: true });
        await label.scrollIntoViewIfNeeded();
        await expect(label).toBeInViewport({ ratio: 1 });
        expect(await label.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
        await page.screenshot({
          path: info.outputPath(
            `long-filter-${theme}-${scale}-${name === west ? 'west' : 'east'}.png`,
          ),
        });
      }
      await dialog.getByRole('checkbox', { name: east }).check();
      await dialog.getByRole('button', { name: 'Применить' }).click();
      await expect(trigger).toHaveAttribute('aria-pressed', 'true');
      await trigger.click();
      await page.keyboard.press('Escape');
    }
    await page.evaluate(() => {
      document.documentElement.style.fontSize = '';
    });
    await trigger.click();
    const dialog = page.getByRole('dialog', { name: 'Фильтр: Источник' });
    await dialog.getByRole('checkbox', { name: west }).click();
    await dialog.getByRole('button', { name: 'Применить' }).click();
    await trigger.focus();
    await page.keyboard.press('Enter');
    const search = dialog.getByRole('textbox');
    await search.fill('Восток');
    await page.keyboard.press('Tab');
    await expect(dialog.getByRole('checkbox', { name: west })).toBeFocused();
    await page.keyboard.press('Space');
    await expect(search).toBeFocused();
    await expect(search).toHaveValue('Восток');
    await expect(dialog.getByRole('checkbox', { name: west })).toHaveCount(0);
    await page.screenshot({ path: info.outputPath(`long-filter-${theme}.png`) });
  });
  test(`table columns persist and access pagination stays server-owned (${theme})`, async ({
    page,
  }, info) => {
    await inventoryFixture(page, theme);
    const entries = Array.from({ length: 55 }, (_, index) => ({
      ...OBSERVED_ACCESS,
      id: `entry-${index}`,
      group_id: `group-${index}`,
      group_name: `Group ${index}`,
    }));
    const reads: { limit: number; offset: number }[] = [];
    await page.route('**/api/access?*', (route) => {
      const query = new URL(route.request().url()).searchParams;
      const limit = Number(query.get('limit') ?? 25);
      const offset = Number(query.get('offset') ?? 0);
      reads.push({ limit, offset });
      return route.fulfill({
        json: {
          items: entries.slice(offset, offset + limit),
          total: 55,
          limit,
          offset,
          sources: [],
        },
      });
    });
    await page.goto('/people/person');
    await expect(page.getByText('1–25 из 55')).toBeVisible();
    await expect(page.getByRole('columnheader', { name: 'Срок', exact: true })).toHaveCount(0);
    await page.getByRole('button', { name: 'Колонки', exact: true }).click();
    await expect(
      page.getByRole('menuitemcheckbox', { name: 'Доступы', exact: true }),
    ).toBeDisabled();
    await expect(
      page.getByRole('menuitemcheckbox', { name: 'Статус', exact: true }),
    ).toBeDisabled();
    await page.getByRole('menuitemcheckbox', { name: 'Срок', exact: true }).click();
    await page.keyboard.press('Escape');
    await expect(page.getByRole('columnheader', { name: 'Срок', exact: true })).toBeVisible();
    await page.reload();
    await expect(page.getByRole('columnheader', { name: 'Срок', exact: true })).toBeVisible();
    await page.getByRole('combobox', { name: 'На странице:' }).click();
    await page.getByRole('option', { name: '50', exact: true }).click();
    await expect(page.getByText('1–50 из 55')).toBeVisible();
    await page.getByRole('button', { name: 'Вперёд', exact: true }).click();
    await expect(page.getByText('51–55 из 55')).toBeVisible();
    await expect(page.getByRole('heading', { level: 4 })).toHaveCount(5);
    expect(reads.at(-1)).toEqual({ limit: 50, offset: 50 });
    await page.getByRole('button', { name: 'Колонки', exact: true }).click();
    await page.getByRole('menuitem', { name: 'Сбросить вид' }).click();
    await expect(page.getByRole('columnheader', { name: 'Срок', exact: true })).toHaveCount(0);
    await page.screenshot({
      path: info.outputPath(`access-table-${theme}.png`),
      fullPage: true,
      animations: 'disabled',
    });
  });

  test(`people use the same table and bundled Piping typography (${theme})`, async ({
    page,
  }, info) => {
    await inventoryFixture(page, theme);
    await page.route(
      (url) => url.pathname === '/api/people',
      (route) =>
        route.fulfill({
          json: {
            items: [
              {
                id: 'person',
                display_name: 'Alex Example',
                login: 'a.example',
                email: 'alex@example.test',
                primary_source_id: OBSERVED_ACCESS.source_id,
                primary_source_name: 'LDAP',
                created_at: '2026-10-01T00:00:00Z',
                retired_at: null,
              },
            ],
            total: 1,
            limit: 25,
            offset: 0,
          },
        }),
    );
    await page.goto('/people');
    await expect(page.getByRole('table', { name: 'Люди', exact: true })).toBeVisible();
    await expect(page.getByRole('link', { name: 'Alex Example' })).toBeVisible();
    const loginBox = await page
      .getByRole('cell', { name: '@a.example', exact: true })
      .boundingBox();
    expect(loginBox?.width).toBeGreaterThanOrEqual(112);
    await page.getByRole('button', { name: 'Колонки', exact: true }).click();
    await page.getByRole('menuitemcheckbox', { name: 'Почта', exact: true }).click();
    await page.keyboard.press('Escape');
    await expect(page.getByRole('columnheader', { name: 'Почта', exact: true })).toHaveCount(0);
    const font = await page.evaluate(async () => {
      const loaded = await document.fonts.load('15px "Medeo Sans"', 'Алекс');
      return {
        family: getComputedStyle(document.body).fontFamily,
        loaded: loaded.some((face) => face.status === 'loaded'),
      };
    });
    expect(font.family).toContain('Medeo Sans');
    expect(font.loaded).toBe(true);
    expect((await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze()).violations).toEqual([]);
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= document.documentElement.clientWidth,
      ),
    ).toBe(true);
    await page.screenshot({
      path: info.outputPath(`people-table-${theme}.png`),
      fullPage: true,
      animations: 'disabled',
    });
  });

  test(`report hierarchy keeps uncertain writes visible without technical clutter (${theme})`, async ({
    page,
  }, info) => {
    const { posts } = await inventoryFixture(page, theme);
    const entry = {
      ...OBSERVED_ACCESS,
      group_name: 'Remote administrators',
      grant: {
        ...MANAGED_GRANT,
        write_in_flight: true,
        apply_state: 'pending' as const,
        expires_at: '2026-11-21T15:00:00Z',
      },
    };
    await page.route('**/api/access?*', (route) =>
      route.fulfill({
        json: {
          items: [entry],
          total: 1,
          limit: 25,
          offset: 0,
          sources: [{ id: entry.source_id, name: entry.source_name }],
        },
      }),
    );
    await page.goto('/reports');
    await expect(page.getByText('Результат не подтверждён', { exact: true })).toBeVisible();
    await expect(
      page.getByText('Повтор заблокирован. Проверьте результат в системе.', { exact: true }),
    ).toBeVisible();
    await expect(page.getByText('Есть доступ', { exact: true })).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Удалить из группы' })).toHaveCount(0);
    const details = page.getByRole('button', {
      name: 'Подробности: Remote administrators',
      exact: true,
    });
    await details.focus();
    await page.keyboard.press('Enter');
    await expect(page.getByText(entry.account_external_id, { exact: true })).not.toBeVisible();
    await expect(page.getByText('Проверено:', { exact: false })).toBeVisible();
    await page.screenshot({
      path: info.outputPath(`report-uncertain-${theme}.png`),
      fullPage: true,
      animations: 'disabled',
    });
    const audit = await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze();
    expect(audit.violations).toEqual([]);
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= document.documentElement.clientWidth,
      ),
    ).toBe(true);
    await page.getByText('Технические сведения', { exact: true }).click();
    await expect(page.getByText(entry.account_external_id, { exact: true })).toBeVisible();
    expect(posts).toEqual([]);
  });

  for (const status of [200, 500, 403] as const) {
    test(`notice archive HTTP ${status} preserves only authorized outcomes (${theme})`, async ({
      page,
    }, info) => {
      const { noticeCursors } = await inventoryFixture(
        page,
        theme,
        ACCESS_PERSON.display_name,
        status,
      );
      await page.goto('/people/person');
      await page.getByRole('button', { name: 'Подробности: Developers 0', exact: true }).click();
      await page.getByText('Напоминания об истечении', { exact: true }).click();
      const current = page.getByText('current@example.test', { exact: true });
      await expect(current).toHaveCount(2000);
      await current.first().scrollIntoViewIfNeeded();
      await page.screenshot({
        path: info.outputPath(`notice-current-${theme}.png`),
        animations: 'disabled',
      });
      const more = page.getByRole('button', {
        name: 'Загрузить более ранние отметки',
        exact: true,
      });
      await more.click();
      if (status === 200) {
        await expect(page.getByText('previous@example.test', { exact: true })).toBeVisible();
        await expect(current).toHaveCount(2000);
        await expect(page.getByText('Принято почтовым сервером', { exact: true })).toHaveCount(
          2000,
        );
        await expect(page.getByText('Исход неизвестен', { exact: true })).toBeVisible();
        await expect(page.getByRole('alert')).toHaveCount(0);
        await expect(more).toHaveCount(0);
      } else if (status === 403) {
        await expect(current).toHaveCount(0);
        await expect(more).toHaveCount(0);
        await expect(page.getByText('Недостаточно прав', { exact: true })).toBeVisible();
      } else {
        await expect(page.getByRole('alert')).toBeVisible();
        await expect(current).toHaveCount(2000);
        await expect(more).toBeEnabled();
      }
      expect(noticeCursors).toEqual(['delivery-1999']);
      await expect(page.getByText('private backend diagnostic', { exact: true })).toHaveCount(0);
      await expect(page.getByText('Отметок доставки пока нет.', { exact: true })).toHaveCount(0);
      await page.screenshot({
        path: info.outputPath(`notice-result-${status}-${theme}.png`),
        animations: 'disabled',
      });
    });
  }

  test(`observed access is compact, read-only and ordinary process navigation is keyboard reachable (${theme})`, async ({
    page,
  }, info) => {
    const { posts } = await inventoryFixture(page, theme);
    await page.goto('/people/person');
    await expect(page.getByRole('heading', { name: 'Alex Example', level: 1 })).toBeVisible();
    await expect(page.getByText('Найдено: 18')).toBeVisible();
    await expect(page.getByRole('heading', { level: 4 })).toHaveCount(18);
    await expect(page.locator('html')).toHaveClass(theme === 'dark' ? /dark/ : /light/);
    await expect(page.getByText('Срок неизвестен')).toHaveCount(0);
    await expect(page.getByText('Срок', { exact: true })).toHaveCount(0);
    await expect(page.getByRole('heading', { name: 'Developers 0', exact: true })).toBeVisible();
    await expect(
      page.getByText('Locator DN: cn=Developers 0,ou=Groups,dc=example,dc=org', { exact: true }),
    ).toHaveCount(0);
    const widths = await page.evaluate(() => ({
      viewport: document.documentElement.clientWidth,
      content: document.documentElement.scrollWidth,
    }));
    expect(widths.content).toBeLessThanOrEqual(widths.viewport);
    await page.screenshot({
      path: info.outputPath(`access-inventory-${info.project.name}.png`),
      fullPage: true,
      animations: 'disabled',
    });
    const details = page.getByRole('button', { name: 'Подробности: Developers 0', exact: true });
    await details.focus();
    await details.press('Enter');
    const expandedId = await details.getAttribute('aria-controls');
    await page
      .locator(`[id="${expandedId}"]`)
      .getByText('Технические сведения', { exact: true })
      .click();
    await expect(
      page.getByText('Locator DN: cn=Developers 0,ou=Groups,dc=example,dc=org', { exact: true }),
    ).toBeVisible();
    await details.press('Enter');
    await expect(page.getByRole('button', { name: /^Действия: Developers/ })).toHaveCount(0);
    const grant = page.getByRole('button', { name: 'Выдать доступ', exact: true });
    await expect(grant).toBeEnabled();
    await grant.press('Enter');
    await expect(page.getByRole('dialog').getByRole('alert')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(grant).toBeFocused();
    const processes = page.getByRole('button', { name: 'Запустить процесс', exact: true });
    await expect(processes).toBeEnabled();
    await processes.focus();
    await processes.press('Enter');
    const picker = page.getByRole('dialog', { name: 'Запустить процесс', exact: true });
    await expect(picker).toBeVisible();
    await expect(picker.getByRole('textbox')).toHaveCount(0);
    await expect(
      picker.getByText(
        'Нет опубликованных процессов. Автор должен настроить и опубликовать процесс.',
      ),
    ).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.getByRole('dialog')).toHaveCount(0);
    await expect(processes).toBeFocused();
    expect(posts).toEqual([]);
    const inventoryAudit = await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze();
    expect(inventoryAudit.violations).toEqual([]);
  });

  test(`global access person links meet WCAG target size with short names (${theme})`, async ({
    page,
  }, info) => {
    await inventoryFixture(page, theme, 'A');
    await page.goto('/reports?report=access&view=all');
    await expect(page.getByText('Найдено: 18')).toBeVisible();
    await expect(page.locator('html')).toHaveClass(theme === 'dark' ? /dark/ : /light/);
    const links = page.getByRole('main').getByRole('link', { name: 'A', exact: true });
    await expect(links).toHaveCount(18);
    await expect(page.getByText('Срок', { exact: true })).toHaveCount(0);
    await page.screenshot({
      path: info.outputPath(`access-report-${theme}.png`),
      fullPage: true,
      animations: 'disabled',
    });
    const audit = await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze();
    expect(audit.violations).toEqual([]);
    for (const link of await links.all()) {
      const box = await link.boundingBox();
      expect(box?.width).toBeGreaterThanOrEqual(24);
      expect(box?.height).toBeGreaterThanOrEqual(24);
    }
    await links.first().focus();
    await page.keyboard.press('Enter');
    await expect(page.getByRole('heading', { name: 'A', level: 1 })).toBeVisible();
  });
}
