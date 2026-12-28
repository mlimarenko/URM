import AxeBuilder from '@axe-core/playwright';
import { expect, test, type Page } from '@playwright/test';
import type { PersonSummary, RunSummary, Source } from '../src/api';
import { WCAG_TAGS } from './accessibility-fixtures';
import { mockAuth } from './auth-fixtures';
import { mockBranding } from './branding-fixtures';

test.use({ timezoneId: 'Europe/Moscow' });

const sourceId = '29500000-0000-4000-8000-000000000001';
const sourceSync: RunSummary = {
  id: '29520000-0000-4000-8000-000000000001',
  workflow_type: 'urm.sync-source',
  temporal_workflow_id: 'sync-source/table-qa',
  temporal_run_id: '29520000-0000-4000-8000-000000000002',
  source_id: sourceId,
  source_name: 'QA directory',
  template_name: null,
  started_at: '2026-11-17T10:00:00Z',
  finished_at: '2026-11-17T10:02:05Z',
  status: 'succeeded',
  is_dry_run: false,
  payload_cleaned_at: null,
  payload_cleanup_available: false,
  payload_cleanup_unavailable_reason: null,
  cancel_requested_by: null,
};
const people: PersonSummary[] = Array.from({ length: 55 }, (_, index) => ({
  id: `29500000-0000-4000-8000-${String(index + 1).padStart(12, '0')}`,
  display_name: `QA Person ${String(index + 1).padStart(3, '0')}`,
  login: `member-${String(index + 1).padStart(3, '0')}`,
  email: `member-${index + 1}@example.invalid`,
  primary_source_id: sourceId,
  primary_source_name: 'QA directory',
  created_at: '2026-11-17T10:00:00Z',
  retired_at: null,
  disabled: false,
}));
const sources: Source[] = Array.from({ length: 55 }, (_, index) => ({
  id: `29510000-0000-4000-8000-${String(index + 1).padStart(12, '0')}`,
  name: `QA source ${String(index + 1).padStart(3, '0')}`,
  kind: 'directory.ldap',
  config: {},
  can_create_person: false,
  requires_person_approval: false,
  sync_requested_at: index % 2 ? '2026-11-17T10:00:00Z' : null,
  created_at: '2026-11-17T10:00:00Z',
  updated_at: '2026-11-17T10:00:00Z',
}));

async function fixture(page: Page, theme: 'light' | 'dark') {
  const requests: URL[] = [];
  await page.addInitScript((mode) => localStorage.setItem('urm.theme', mode), theme);
  await page.route('**/version', (route) =>
    route.fulfill({
      json: { name: 'urm', version: 'fixture', revision: 'URM-295', built_at: null },
    }),
  );
  await page.route(
    (url) => url.pathname.startsWith('/api/'),
    async (route) => {
      const url = new URL(route.request().url());
      if (url.pathname === '/api/auth/me') {
        return route.fulfill({
          json: {
            subject: 'table-qa',
            display_name: 'Table QA',
            role: 'urm-readonly',
            permissions: ['people.read', 'runs.read', 'sources.manage', 'secrets.manage'],
          },
        });
      }
      if (url.pathname === '/api/sources') return route.fulfill({ json: sources });
      if (url.pathname === '/api/providers') return route.fulfill({ json: [] });
      if (url.pathname === '/api/secrets')
        return route.fulfill({
          json: [
            { name: 'QA before', key_version: 1, created_at: '2026-11-16T23:59:59Z' },
            { name: 'QA boundary', key_version: 1, created_at: '2026-11-17T23:59:59Z' },
            { name: 'QA after', key_version: 1, created_at: '2026-11-18T00:00:00Z' },
          ],
        });
      if (url.pathname === '/api/telemetry/config')
        return route.fulfill({ json: { enabled: false } });
      if (url.pathname === '/api/runs') {
        requests.push(url);
        return route.fulfill({
          json: { items: [sourceSync], total: 1, limit: 25, offset: 0 },
        });
      }
      if (url.pathname === '/api/people') {
        requests.push(url);
        const filters: unknown = JSON.parse(url.searchParams.get('filters') ?? '{}');
        let items = people;
        if (JSON.stringify(filters) === JSON.stringify({ login: { text: 'member-051' } })) {
          items = [people[50]!];
        } else if (JSON.stringify(filters) === JSON.stringify({ login: { text: 'no-match' } })) {
          items = [];
        } else {
          expect(filters).toEqual({});
        }
        const offset = Number(url.searchParams.get('offset') ?? 0);
        const limit = Number(url.searchParams.get('limit') ?? 25);
        return route.fulfill({
          json: { items: items.slice(offset, offset + limit), total: items.length, limit, offset },
        });
      }
      return route.fulfill({ status: 404, body: 'Unknown synthetic table fixture endpoint' });
    },
  );
  await mockAuth(page);
  await mockBranding(page);
  return requests;
}

async function applyTextFilter(page: Page, column: string, value: string) {
  await page.getByRole('button', { name: `Фильтр: ${column}`, exact: true }).click();
  await page.getByRole('textbox', { name: column, exact: true }).fill(value);
  await page.getByRole('button', { name: 'Применить', exact: true }).click();
  await expect(page.getByRole('dialog', { includeHidden: true })).toHaveCount(0);
}

async function noPageOverflow(page: Page) {
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= document.documentElement.clientWidth,
    ),
  ).toBe(true);
}

for (const theme of ['light', 'dark'] as const) {
  test(`server filters reset the page, retain header controls, and preserve columns (${theme})`, async ({
    page,
  }, info) => {
    const requests = await fixture(page, theme);
    await page.goto('/people');
    await expect(page.getByText('1–25 из 55', { exact: true })).toBeVisible();
    await page.getByRole('button', { name: 'Вперёд', exact: true }).click();
    await expect(page.getByText('26–50 из 55', { exact: true })).toBeVisible();

    await applyTextFilter(page, 'Логин', 'member-051');
    await expect(page.getByRole('cell', { name: '@member-051', exact: true })).toBeVisible();
    await expect(page.getByText('1–1 из 1', { exact: true })).toBeVisible();
    expect(requests.at(-1)?.searchParams.get('offset')).toBe('0');
    expect(JSON.parse(requests.at(-1)?.searchParams.get('filters') ?? '{}')).toEqual({
      login: { text: 'member-051' },
    });

    await page.getByRole('button', { name: 'Колонки', exact: true }).click();
    await expect(page.getByRole('menuitemcheckbox', { name: 'Логин', exact: true })).toBeDisabled();
    await expect(page.getByRole('menu')).toHaveCSS('opacity', '1');
    expect((await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze()).violations).toEqual([]);
    await page.screenshot({ path: info.outputPath(`columns-${theme}.png`), fullPage: true });
    await page.getByRole('menuitemcheckbox', { name: 'Почта', exact: true }).click();
    await page.keyboard.press('Escape');
    await expect(page.getByRole('columnheader', { name: /^Почта/ })).toHaveCount(0);
    await page.reload();
    await expect(page.getByRole('cell', { name: '@member-051', exact: true })).toBeVisible();
    await expect(page.getByRole('columnheader', { name: /^Почта/ })).toHaveCount(0);

    await applyTextFilter(page, 'Логин', 'no-match');
    await expect(page.getByRole('button', { name: 'Фильтр: Логин', exact: true })).toBeVisible();
    await expect(page.locator('tbody tr[data-entity-id]')).toHaveCount(0);
    await expect(page.getByRole('table')).toBeVisible();
    await page.getByRole('button', { name: 'Сбросить фильтры', exact: true }).click();
    await expect(page.getByText('1–25 из 55', { exact: true })).toBeVisible();

    const gear = page.getByRole('button', { name: 'Колонки', exact: true });
    await gear.focus();
    await page.keyboard.press('Enter');
    await expect(page.getByRole('menuitemcheckbox', { name: 'Почта', exact: true })).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(gear).toBeFocused();
    await expect(page.getByRole('menu', { includeHidden: true })).toHaveCount(0);
    await noPageOverflow(page);
    expect((await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze()).violations).toEqual([]);
    await page.screenshot({
      path: info.outputPath(`people-${theme}.png`),
      fullPage: true,
    });
  });

  test(`local filters find rows beyond the current page and reset pagination (${theme})`, async ({
    page,
  }, info) => {
    await fixture(page, theme);
    await page.goto('/sources');
    await expect(page.getByText('1–25 из 55', { exact: true })).toBeVisible();
    await applyTextFilter(page, 'Источник', 'QA source 053');
    await expect(page.getByRole('table').getByText('QA source 053', { exact: true })).toBeVisible();
    await expect(page.getByText('1–1 из 1', { exact: true })).toBeVisible();
    await page
      .getByRole('button', { name: 'Фильтр: Синхронизация источника', exact: true })
      .click();
    await page.getByRole('checkbox', { name: 'В очереди', exact: true }).click();
    await page.getByRole('button', { name: 'Применить', exact: true }).click();
    await expect(page.locator('tbody tr[data-entity-id]')).toHaveCount(0);
    await expect(page.getByRole('table')).toBeVisible();
    await page.getByRole('button', { name: 'Сбросить фильтры', exact: true }).click();
    await expect(page.getByText('1–25 из 55', { exact: true })).toBeVisible();
    await page.getByRole('combobox', { name: 'На странице:', exact: true }).click();
    await page.getByRole('option', { name: '50', exact: true }).click();
    await expect(page.getByText('1–50 из 55', { exact: true })).toBeVisible();
    await expect(page.getByRole('listbox', { includeHidden: true })).toHaveCount(0);
    await expect(page.getByRole('main')).toBeVisible();
    const viewport = page.getByRole('group', { name: 'Источники', exact: true });
    expect(
      await viewport.evaluate(
        (element) =>
          element.clientHeight < window.innerHeight && element.scrollHeight > element.clientHeight,
      ),
    ).toBe(true);
    await viewport.evaluate((element) => {
      element.scrollTop = element.scrollHeight;
    });
    const headerTop = await page
      .getByRole('columnheader', { name: 'Источник', exact: true })
      .evaluate((element) => element.getBoundingClientRect().top);
    const viewportTop = await viewport.evaluate((element) => element.getBoundingClientRect().top);
    expect(Math.abs(headerTop - viewportTop)).toBeLessThanOrEqual(2);
    await viewport.evaluate((element) => {
      element.scrollTop = 0;
    });
    await page
      .getByRole('columnheader', { name: 'Источник', exact: true })
      .scrollIntoViewIfNeeded();
    await page.getByRole('heading', { name: 'Источники', exact: true }).scrollIntoViewIfNeeded();
    await noPageOverflow(page);
    expect((await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze()).violations).toEqual([]);
    await page.screenshot({
      path: info.outputPath(`sources-${theme}.png`),
      fullPage: true,
    });
  });

  test(`date filters validate bounds and include the whole last day (${theme})`, async ({
    page,
  }, info) => {
    await fixture(page, theme);
    await page.goto('/secrets');
    await expect(page.getByText('1–3 из 3', { exact: true })).toBeVisible();
    await page.getByRole('button', { name: 'Фильтр: Время', exact: true }).click();
    await expect(page.getByText('Даты по UTC', { exact: true })).toBeVisible();
    await expect(page.getByRole('dialog')).toHaveCSS('opacity', '1');
    const popup = await page.getByRole('dialog').boundingBox();
    const size = page.viewportSize()!;
    expect(popup).not.toBeNull();
    expect(popup!.x).toBeGreaterThanOrEqual(0);
    expect(popup!.x + popup!.width).toBeLessThanOrEqual(size.width);
    expect(popup!.y + popup!.height).toBeLessThanOrEqual(size.height);
    expect((await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze()).violations).toEqual([]);
    await page.screenshot({ path: info.outputPath(`date-popup-${theme}.png`), fullPage: true });
    const from = page.getByLabel('От', { exact: true });
    const to = page.getByLabel('До', { exact: true });
    await from.fill('2026-11-18');
    await to.fill('2026-11-17');
    expect(await from.evaluate((element: HTMLInputElement) => element.validity.valid)).toBe(false);
    await page.getByRole('button', { name: 'Применить', exact: true }).click();
    await expect(page.getByRole('button', { name: 'Применить', exact: true })).toBeVisible();
    await from.fill('2026-11-17');
    await page.getByRole('button', { name: 'Применить', exact: true }).click();
    await expect(page.getByRole('table').getByText('QA boundary', { exact: true })).toBeVisible();
    await expect(page.getByText('1–1 из 1', { exact: true })).toBeVisible();
    await expect(page.getByRole('dialog', { includeHidden: true })).toHaveCount(0);
    await noPageOverflow(page);
    expect((await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze()).violations).toEqual([]);
    await page.screenshot({ path: info.outputPath(`dates-${theme}.png`), fullPage: true });
  });

  test(`run filters disclose name scope and seconds while type selection stays localized (${theme})`, async ({
    page,
  }, info) => {
    const requests = await fixture(page, theme);
    await page.goto('/runs');
    await expect(page.getByRole('link', { name: /^Синхронизация источника/ })).toBeVisible();
    await page.getByRole('button', { name: 'Фильтр: Процесс', exact: true }).click();
    await expect(page.getByRole('dialog')).toHaveAccessibleDescription(
      'Название процесса или источник. Тип процесса выбирается над таблицей.',
    );
    await page.keyboard.press('Escape');
    await page.getByRole('combobox', { name: 'Все типы', exact: true }).click();
    await page.getByRole('option', { name: 'Синхронизация источника', exact: true }).click();
    await expect
      .poll(() => requests.at(-1)?.searchParams.get('workflow_type'))
      .toBe('urm.sync-source');
    await expect(page.getByRole('listbox', { includeHidden: true })).toHaveCount(0);
    await page.getByRole('button', { name: 'Фильтр: Длительность', exact: true }).click();
    const dialog = page.getByRole('dialog', { name: 'Фильтр: Длительность', exact: true });
    await expect(dialog).toHaveAccessibleDescription('Значения в секундах');
    await expect(dialog).toHaveCSS('opacity', '1');
    const bounds = await dialog.boundingBox();
    expect(bounds!.x).toBeGreaterThanOrEqual(0);
    expect(bounds!.x + bounds!.width).toBeLessThanOrEqual(page.viewportSize()!.width);
    expect(bounds!.y + bounds!.height).toBeLessThanOrEqual(page.viewportSize()!.height);
    expect((await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze()).violations).toEqual([]);
    await page.screenshot({ path: info.outputPath(`duration-${theme}.png`), fullPage: true });
    await page.getByLabel('От', { exact: true }).fill('120');
    await page.getByLabel('До', { exact: true }).fill('130');
    await page.getByRole('button', { name: 'Применить', exact: true }).click();
    await expect
      .poll(() => requests.at(-1)?.searchParams.get('filters'))
      .toBe(JSON.stringify({ duration: { from: '120', to: '130' } }));
    await expect(page.getByRole('dialog', { includeHidden: true })).toHaveCount(0);
    await noPageOverflow(page);
  });
}
