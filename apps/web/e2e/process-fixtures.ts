import { expect, type Page } from '@playwright/test';

/** Format an instant for a native datetime-local input in the browser's timezone. */
export function localDateTime(page: Page, iso: string): Promise<string> {
  return page.evaluate((value) => {
    const date = new Date(value);
    if (!Number.isFinite(date.getTime())) throw new Error('Invalid E2E expiry instant');
    const pad = (part: number) => String(part).padStart(2, '0');
    return `${String(date.getFullYear())}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
  }, iso);
}

export async function publishCurrentProcess(page: Page, name: string): Promise<number> {
  const current = await page.request.get(`/api/templates/${name}`);
  expect(current.status()).toBe(200);
  const { revision } = (await current.json()) as { revision: number };
  const published = await page.request.post(`/api/templates/${name}/publish`, {
    data: { expected_revision: revision },
  });
  expect(published.status()).toBe(200);
  const detail = (await published.json()) as { revision: number };
  return detail.revision;
}
