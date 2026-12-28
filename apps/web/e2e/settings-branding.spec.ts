import { expect, test, type Locator, type Page } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import { textContrast } from './branding-fixtures';

// Singleton mutations run once; the same session covers both shell layouts.
test.use({ viewport: { width: 1440, height: 900 }, reducedMotion: 'reduce' });

async function holdNextRequest(page: Page, url: string) {
  let release!: () => void;
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route(
    url,
    async (route) => {
      await pending;
      await route.continue();
    },
    { times: 1 },
  );
  return release;
}

async function checkIndicatorMotion(page: Page, indicators: Locator, label: Locator) {
  await expect(indicators.first()).toBeVisible();
  const targets = await indicators.all();
  for (const reducedMotion of ['no-preference', 'reduce', 'no-preference', 'reduce'] as const) {
    await page.emulateMedia({ reducedMotion });
    await expect(label).toBeVisible();
    for (const target of targets) {
      await expect(target).toBeVisible();
      await expect
        .poll(() =>
          target.evaluate((element) =>
            document
              .getAnimations()
              .some(({ effect }) => effect instanceof KeyframeEffect && effect.target === element),
          ),
        )
        .toBe(reducedMotion === 'no-preference');
    }
  }
}

test('branding survives reload, appears without a session, and resets', async ({ page }) => {
  const callback = await signInAtKeycloak(
    page,
    'e2e-admin',
    process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '',
  );
  expect(callback.status()).toBe(303);
  const releaseLoad = await holdNextRequest(page, '**/api/branding');
  try {
    await page.goto('/settings', { waitUntil: 'domcontentloaded' });
    const tab = page.getByRole('tab', { name: 'Оформление' });
    await tab.focus();
    await tab.press('Enter');
    const loading = page.getByRole('tabpanel').locator('[aria-busy="true"]');
    await checkIndicatorMotion(
      page,
      loading.locator('.animate-pulse'),
      loading.getByText('Загрузка…', { exact: true }),
    );
    await expect(tab).toBeFocused();
  } finally {
    releaseLoad();
  }
  try {
    await expect(page.getByRole('radio', { name: 'Графит' })).toBeChecked();
    await page.getByRole('radio', { name: 'Океан' }).check();
    await expect(page.getByLabel('Предпросмотр светлой темы')).toHaveCSS('--primary', '#0369a1');
    const original = await (await page.request.get('/api/branding')).json();
    expect(original.light_primary).toBe('#171717');
    const releaseSave = await holdNextRequest(page, '**/api/settings/branding');
    const presetSave = page.waitForResponse(
      (response) =>
        response.url().endsWith('/api/settings/branding') && response.request().method() === 'PUT',
    );
    try {
      await page.getByRole('button', { name: 'Применить оформление' }).click();
      const saving = page.getByRole('button', { name: 'Сохраняем…', disabled: true });
      await checkIndicatorMotion(page, saving.locator('.animate-spin'), saving);
    } finally {
      releaseSave();
    }
    expect((await presetSave).status()).toBe(200);
    await expect(page.getByRole('button', { name: 'Применить оформление' })).toBeEnabled();
    await page.reload();
    await page.getByRole('tab', { name: 'Оформление' }).click();
    await expect(page.getByRole('radio', { name: 'Океан' })).toBeChecked();
    const primary = await page
      .locator(':root')
      .evaluate((root) => getComputedStyle(root).getPropertyValue('--primary').trim());
    await expect(page.locator(':root')).toHaveCSS('--ring', primary);
    const foreground = await page.locator('body').evaluate((body) => getComputedStyle(body).color);
    await expect(page.getByRole('link', { name: 'Настройки', exact: true })).toHaveCSS(
      'color',
      foreground,
    );
    // The API accepts this pair at its contrast boundary; primary text on a tint does not.
    await page.getByLabel('Основной цвет светлой темы', { exact: true }).fill('#e10041');
    await page.getByLabel('Основной цвет тёмной темы', { exact: true }).fill('#ededed');
    const png = await page.evaluate(() => {
      const canvas = document.createElement('canvas');
      canvas.width = 32;
      canvas.height = 32;
      const context = canvas.getContext('2d');
      if (!context) throw new Error('canvas unavailable');
      context.fillStyle = '#123456';
      context.fillRect(0, 0, 32, 32);
      return canvas.toDataURL('image/png').split(',')[1] ?? '';
    });
    await page
      .getByLabel('Значок вкладки (favicon)', { exact: true })
      .setInputFiles({
        name: 'favicon.png',
        mimeType: 'image/png',
        buffer: Buffer.from(png, 'base64'),
      });
    await page.getByLabel('Логотип PNG', { exact: true }).setInputFiles({
      name: 'brand.png',
      mimeType: 'image/png',
      buffer: Buffer.from(png, 'base64'),
    });
    const savedResponse = page.waitForResponse(
      (response) =>
        response.url().endsWith('/api/settings/branding') && response.request().method() === 'PUT',
    );
    await page.getByRole('button', { name: 'Применить оформление' }).click();
    expect((await savedResponse).status()).toBe(200);
    const saved = (await (await page.request.get('/api/branding')).json()) as {
      logo_url: string;
      favicon_url: string;
      custom_logo: boolean;
      custom_favicon: boolean;
    };
    expect(saved.custom_logo).toBe(true);
    expect(saved.custom_favicon).toBe(true);
    await page.reload();
    await page.getByRole('tab', { name: 'Оформление' }).click();
    await expect(page.getByText('Своя палитра', { exact: true })).toBeVisible();
    await expect(page.getByLabel('Основной цвет светлой темы', { exact: true })).toHaveValue(
      '#e10041',
    );
    for (const width of [1440, 390]) {
      await page.setViewportSize({ width, height: 900 });
      for (const mode of ['light', 'dark'] as const) {
        const isDark = await page
          .locator(':root')
          .evaluate((root) => root.classList.contains('dark'));
        if (isDark !== (mode === 'dark')) {
          await page.locator('header [aria-haspopup=menu]').click();
          await page
            .getByRole('menuitem', {
              name: mode === 'dark' ? 'Включить тёмную тему' : 'Включить светлую тему',
            })
            .click();
        }
        if (width === 390) await page.getByRole('button', { name: 'Открыть навигацию' }).click();
        const active = page.getByRole('link', { name: 'Настройки', exact: true });
        const hovered = page.getByRole('link', { name: 'Обзор', exact: true });
        await hovered.hover();
        // A snapshot during the theme transition is not its final hover target.
        await expect
          .poll(
            async () => {
              const [activeBackground, hoverBackground] = await Promise.all(
                [active, hovered].map((link) =>
                  link.evaluate((element) => getComputedStyle(element).backgroundColor),
                ),
              );
              return activeBackground === hoverBackground;
            },
            { message: `${width}/${mode} active and hovered navigation backgrounds match` },
          )
          .toBe(true);
        for (const link of [active, hovered]) {
          expect(
            await textContrast(link),
            `${width}/${mode} navigation on an API-accepted custom palette`,
          ).toBeGreaterThanOrEqual(4.5);
        }
        if (width === 390) await page.keyboard.press('Escape');
      }
    }
    await expect(page.locator('aside img')).toHaveAttribute('src', saved.logo_url);
    await expect(page.locator('link[rel="icon"]')).toHaveAttribute('href', saved.favicon_url);
    const image = await page.request.get(saved.favicon_url);
    expect(image.headers()['content-type']).toBe('image/png');
    expect(image.headers()['x-content-type-options']).toBe('nosniff');
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.getByRole('banner').locator('img')).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(
      true,
    );
    const challengeResponse = await page.request.get('/api/auth/csrf');
    expect(challengeResponse.status()).toBe(200);
    const challenge: unknown = await challengeResponse.json();
    const logoutResponse = await page.request.post('/api/auth/logout', { data: challenge });
    expect(logoutResponse.status()).toBe(204);
    await page.context().clearCookies();
    await page.reload();
    await expect(page.getByRole('link', { name: 'Войти через SSO' })).toBeVisible();
    await expect(page.getByRole('main').locator('img')).toHaveAttribute('src', saved.logo_url);
    const secondCallback = await signInAtKeycloak(
      page,
      'e2e-admin',
      process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '',
    );
    expect(secondCallback.status()).toBe(303);
    await page.goto('/settings');
    await page.getByRole('tab', { name: 'Оформление' }).click();
    page.once('dialog', (dialog) => dialog.accept());
    await page.getByRole('button', { name: 'Вернуть стандартное оформление' }).click();
    await expect(page.getByLabel('Основной цвет светлой темы', { exact: true })).toHaveValue(
      '#171717',
    );
    expect(
      ((await (await page.request.get('/api/branding')).json()) as { custom_logo: boolean })
        .custom_logo,
    ).toBe(false);
  } finally {
    await page.request.delete('/api/settings/branding');
  }
});
