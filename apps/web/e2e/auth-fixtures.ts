import type { Page } from '@playwright/test';

/** Synthetic API owners advertise the same OIDC-only default as development MSW. */
export async function mockAuth(page: Page): Promise<void> {
  let csrfToken = crypto.randomUUID();
  await page.route(
    (url) => url.pathname === '/api/auth/methods',
    (route) => route.fulfill({ json: { oidc: true, local: false } }),
  );
  await page.route(
    (url) => url.pathname === '/api/auth/csrf',
    (route) => route.fulfill({ json: { csrf_token: csrfToken } }),
  );
  await page.route(
    (url) => url.pathname === '/api/auth/logout',
    async (route) => {
      const request = route.request();
      let body: unknown;
      try {
        body = request.postDataJSON();
      } catch {
        // Malformed JSON cannot authorize the synthetic logout write.
        await route.fulfill({ status: 403 });
        return;
      }
      if (
        request.method() !== 'POST' ||
        typeof body !== 'object' ||
        body === null ||
        !('csrf_token' in body) ||
        body.csrf_token !== csrfToken
      ) {
        await route.fulfill({ status: 403 });
        return;
      }
      csrfToken = crypto.randomUUID();
      await route.fulfill({ status: 204 });
    },
  );
  await page.route(
    (url) => url.pathname === '/api/auth/local/login',
    (route) => route.fulfill({ status: 503 }),
  );
}
