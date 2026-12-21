import { expect, test } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import { textContrast } from './branding-fixtures';

// Singleton mutations run once; the same session covers both shell layouts.
test.use({ viewport: { width: 1440, height: 900 }, reducedMotion: 'reduce' });

test('branding survives reload, appears without a session, and resets', async ({ page }) => {
  const callback = await signInAtKeycloak(
    page,
    'e2e-admin',
    process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '',
  );
  expect(callback.status()).toBe(303);
  await page.goto('/settings');
  await page
    .locator('summary')
    .filter({ hasText: /^Оформление$/ })
    .click();
  try {
    await expect(page.getByRole('radio', { name: 'Графит' })).toBeChecked();
    await page.getByRole('radio', { name: 'Океан' }).check();
    await expect(page.getByLabel('Предпросмотр светлой темы')).toHaveCSS('--primary', '#0369a1');
    const original = await (await page.request.get('/api/branding')).json();
    expect(original.light_primary).toBe('#171717');
    const presetSave = page.waitForResponse(
      (response) =>
        response.url().endsWith('/api/settings/branding') && response.request().method() === 'PUT',
    );
    await page.getByRole('button', { name: 'Применить оформление' }).click();
    expect((await presetSave).status()).toBe(200);
    await page.reload();
    await page
      .locator('summary')
      .filter({ hasText: /^Оформление$/ })
      .click();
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
    await page.getByText('Настроить свои цвета', { exact: true }).click();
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
    await page.getByLabel('Логотип PNG').setInputFiles({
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
    };
    expect(saved.custom_logo).toBe(true);
    await page.reload();
    await page
      .locator('summary')
      .filter({ hasText: /^Оформление$/ })
      .click();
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
    await page
      .locator('summary')
      .filter({ hasText: /^Оформление$/ })
      .click();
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
