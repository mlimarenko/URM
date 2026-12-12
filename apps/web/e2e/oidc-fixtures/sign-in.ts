import { test, type Page } from '@playwright/test';

// Shared by oidc-login.spec.ts and settings-group-role-mapping.spec.ts: drives
// the Keycloak login form for the e2e realm (setup-realm.mjs) and waits for
// urm-api's own callback response, not just the page navigation, so a caller
// can assert on its status (303 on success, 403 for an unmapped group).
export async function signInAtKeycloak(page: Page, username: string, password: string) {
  const diagnostic = Reflect.get(globalThis, Symbol.for('urm.e2e.session-diagnostic-context'));
  if (typeof diagnostic === 'function') {
    diagnostic(page.context(), {
      workerIndex: test.info().workerIndex,
      testId: test.info().testId,
    });
  }
  await page.goto('/api/auth/login');
  await page.locator('#username').fill(username);
  await page.locator('#password').fill(password);
  const callback = page.waitForResponse((response) =>
    response.url().includes('/api/auth/callback'),
  );
  await page.locator('#kc-login').click();
  return callback;
}
