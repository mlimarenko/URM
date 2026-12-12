import { expect, type Page } from '@playwright/test';

async function runSequentially<T>(
  items: Iterable<T>,
  fn: (item: T) => Promise<void>,
): Promise<void> {
  for (const item of items) await fn(item);
}

export function assertCredentialDelivery(texts: string[], login: string, address: string): void {
  // The published notification body begins with the run's unique login. Count
  // every message for that identity before validating the complete body.
  const delivered = texts.filter((text) => text.trim().split('\n')[0] === `Login: ${login}`);
  expect(delivered).toHaveLength(1);
  expect(delivered[0]?.trim()).toBe(`Login: ${login}\nContact email: ${address}`);
}

export async function expectCredentialDelivery(
  page: Page,
  recipient: string,
  login: string,
  address: string,
): Promise<void> {
  const response = await page.request.get('https://mailpit:8025/api/v1/messages?limit=100');
  expect(response.ok()).toBe(true);
  const summary = (await response.json()) as {
    total: number;
    messages: { ID: string; Subject: string; To: { Address: string }[] }[];
  };
  // Do not silently count only a truncated page of duplicate deliveries.
  expect(summary.total).toBeLessThanOrEqual(summary.messages.length);
  const candidates = summary.messages.filter(
    (message) =>
      message.Subject === 'Account credentials' &&
      message.To.some((to) => to.Address === recipient),
  );
  const texts: string[] = [];
  await runSequentially(candidates, async (candidate) => {
    const message = await page.request.get(`https://mailpit:8025/api/v1/message/${candidate.ID}`);
    expect(message.ok()).toBe(true);
    const body = (await message.json()) as { Text: string };
    expect(typeof body.Text).toBe('string');
    texts.push(body.Text);
  });
  assertCredentialDelivery(texts, login, address);
}
