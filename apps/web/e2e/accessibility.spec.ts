import AxeBuilder from '@axe-core/playwright';
import { expect, test, type Page, type TestInfo } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import { renderedThemeColor, textContrast } from './branding-fixtures';

import { WCAG_TAGS } from './accessibility-fixtures';
const ADMIN_PASSWORD = process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '';

async function checkScreen(page: Page, info: TestInfo, screen: string) {
  const result = await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze();
  await page.screenshot({ path: info.outputPath(`${screen}.png`), fullPage: true });
  return result.violations.map((violation) => ({
    screen,
    id: violation.id,
    impact: violation.impact,
    targets: violation.nodes.map((node) => node.target),
  }));
}

const variants = [
  {
    language: 'ru',
    theme: 'light',
    prompt: 'Войдите, чтобы открыть портал.',
    overview: 'Оперативный обзор',
    people: 'Люди',
    processes: 'Процессы',
    access: 'Отчёты',
    conflicts: 'Несколько назначений URM: 2. Требуется разбор.',
    openPersonAccess: 'Открыть доступы человека',
    listMode: 'Режим списка',
    history: 'История',
    toLight: 'Включить светлую тему',
    toDark: 'Включить тёмную тему',
    openNav: 'Открыть навигацию',
    closeNav: 'Закрыть навигацию',
  },
  {
    language: 'en',
    theme: 'dark',
    prompt: 'Sign in to open the portal.',
    overview: 'Operational overview',
    people: 'People',
    processes: 'Processes',
    access: 'Reports',
    conflicts: 'Multiple URM assignments: 2. Review required.',
    openPersonAccess: 'Open person access',
    listMode: 'List view',
    history: 'History',
    toLight: 'Switch to light theme',
    toDark: 'Switch to dark theme',
    openNav: 'Open navigation',
    closeNav: 'Close navigation',
  },
] as const;

for (const variant of variants) {
  test(`primary screens: axe WCAG A/AA (${variant.language}/${variant.theme})`, async ({
    page,
  }, info: TestInfo) => {
    test.setTimeout(300_000);
    const violations: Awaited<ReturnType<typeof checkScreen>> = [];
    if (info.project.name === 'desktop') await page.setViewportSize({ width: 1440, height: 1000 });
    await page.addInitScript(
      ({ language, theme }) => {
        localStorage.setItem('urm.language', language);
        localStorage.setItem('urm.theme', theme);
      },
      { language: variant.language, theme: variant.theme },
    );

    await page.context().clearCookies();
    await page.goto('/people');
    await expect(page.locator('html')).toHaveAttribute('lang', variant.language);
    await expect(page.getByText(variant.prompt)).toBeVisible();
    await expect
      .poll(() => page.locator('html').evaluate((html) => html.classList.contains('dark')))
      .toBe(variant.theme === 'dark');
    violations.push(...(await checkScreen(page, info, 'signed-out')));

    const runsResponse = page.waitForResponse(
      (response) => new URL(response.url()).pathname === '/api/runs' && response.status() === 200,
    );
    const callback = await signInAtKeycloak(page, 'e2e-admin', ADMIN_PASSWORD);
    expect(callback.status()).toBe(303);
    await page.waitForURL('**/');
    await expect(page.getByRole('heading', { name: variant.overview, level: 1 })).toBeVisible();
    await runsResponse;
    await expect(page.locator('html')).toHaveAttribute('lang', variant.language);

    if (variant.theme === 'dark') {
      const darkBackground = await page
        .locator('body')
        .evaluate((body) => getComputedStyle(body).backgroundColor);
      // The control names the action it performs, so its name flips with the theme.
      await page.locator('header [aria-haspopup=menu]').click();
      await page.getByRole('menuitem', { name: variant.toLight }).last().click();
      await expect
        .poll(() => page.locator('body').evaluate((body) => getComputedStyle(body).backgroundColor))
        .not.toBe(darkBackground);
      await page.locator('header [aria-haspopup=menu]').click();
      await page.getByRole('menuitem', { name: variant.toDark }).last().click();
      await expect
        .poll(() => page.locator('body').evaluate((body) => getComputedStyle(body).backgroundColor))
        .toBe(darkBackground);
    }
    // The seeded overdue grant links to the person's access. It does not mutate access.
    const action = page.getByRole('link', { name: variant.openPersonAccess, exact: true });
    await expect(action).toBeVisible();
    await action.hover();
    await expect(action).toHaveCSS('background-color', await renderedThemeColor(page, '--primary'));
    await expect(action).toHaveCSS('color', await renderedThemeColor(page, '--primary-foreground'));
    await expect(action).toHaveAttribute('href', /^\/people\/[0-9a-f-]+$/);
    expect(await textContrast(action)).toBeGreaterThanOrEqual(4.5);
    violations.push(...(await checkScreen(page, info, 'overview')));

    await page.goto('/people?q=E2E%20Person%2001');
    await expect(page.getByRole('heading', { name: variant.people, level: 1 })).toBeVisible();
    await expect(page.getByRole('link', { name: /E2E Person 01/ })).toBeVisible();
    violations.push(...(await checkScreen(page, info, 'people')));

    await page.goto('/processes');
    await expect(page.getByRole('heading', { name: variant.processes, level: 1 })).toBeVisible();
    await expect(page.getByRole('link', { name: /e2e-template-run/ })).toBeVisible();
    violations.push(...(await checkScreen(page, info, 'processes')));

    await page.goto('/reports?report=access&view=all&q=E2E%20Person%2015');
    await expect(page.getByRole('heading', { name: variant.access, level: 1 })).toBeVisible();
    const section = page.getByRole('region', {
      name: variant.language === 'ru' ? 'Сроки и проблемы доступов' : 'Access expiry and problems',
      exact: true,
    });
    const rows = section.locator('[data-entity-id]').filter({ hasText: 'E2E Person 15' });
    await expect(rows).toHaveCount(1);
    await expect(rows.getByText(variant.conflicts, { exact: true })).toBeVisible();
    violations.push(...(await checkScreen(page, info, 'access')));

    await section.getByRole('combobox', { name: variant.listMode }).click();
    await page.getByRole('option', { name: variant.history, exact: true }).click();
    await expect(rows).toHaveCount(3);
    // Data can arrive before Radix removes the closing popup and aria-hidden.
    await expect(page.getByRole('listbox', { includeHidden: true })).toHaveCount(0);
    violations.push(...(await checkScreen(page, info, 'access-history')));
    expect(violations, `axe A/AA findings (${variant.language}/${variant.theme})`).toEqual([]);
  });
}
