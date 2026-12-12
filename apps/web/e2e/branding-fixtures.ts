import { readFileSync } from 'node:fs';
import type { Locator, Page } from '@playwright/test';
import { brandingFixture } from '../src/test/branding';

// The real API and deterministic browser fixtures use the same trusted asset.
const defaultLogo = readFileSync(
  new URL('../../api/crates/urm-api/src/settings/branding.svg', import.meta.url),
);

export async function mockBranding(page: Page): Promise<void> {
  await page.route(
    (url) => url.pathname === '/api/branding',
    (route) => route.fulfill({ json: brandingFixture }),
  );
  await page.route(
    (url) => [brandingFixture.logo_url, brandingFixture.favicon_url].includes(url.pathname),
    (route) =>
      route.fulfill({
        contentType: 'image/svg+xml',
        headers: { 'x-content-type-options': 'nosniff' },
        body: defaultLogo,
      }),
  );
}

/** Resolve a declared theme color without sampling an in-flight transition. */
export function renderedThemeColor(page: Page, token: string): Promise<string> {
  return page.evaluate((variable) => {
    const probe = document.createElement('span');
    probe.hidden = true;
    probe.style.backgroundColor = `var(${variable})`;
    document.body.append(probe);
    const color = getComputedStyle(probe).backgroundColor;
    probe.remove();
    return color;
  }, token);
}

/** Measure rendered colors, including CSS color-mix, in the browser's sRGB canvas. */
export function textContrast(locator: Locator): Promise<number> {
  return locator.evaluate((element) => {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1;
    const context = canvas.getContext('2d');
    if (!context) throw new Error('canvas unavailable');
    const luminance = (color: string) => {
      context.clearRect(0, 0, 1, 1);
      context.fillStyle = color;
      context.fillRect(0, 0, 1, 1);
      const [red = 0, green = 0, blue = 0, alpha] = context.getImageData(0, 0, 1, 1).data;
      if (alpha !== 255) throw new Error('contrast measurement needs an opaque background');
      return (
        [
          [red, 0.2126],
          [green, 0.7152],
          [blue, 0.0722],
        ] as const
      ).reduce((sum, [channel, weight]) => {
        const value = channel / 255;
        return sum + weight * (value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4);
      }, 0);
    };
    const style = getComputedStyle(element);
    const text = luminance(style.color);
    const background = luminance(style.backgroundColor);
    return (Math.max(text, background) + 0.05) / (Math.min(text, background) + 0.05);
  });
}
