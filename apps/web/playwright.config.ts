import { defineConfig, devices } from '@playwright/test';

// Сквозной сценарий `full-flow.spec.ts` требует изолированного стенда с
// воркером, каталогом и почтой (`deploy/compose`, флаг E2E_FULL_STACK=1) и
// гоняется один раз, на проекте desktop. Выбор делает конфиг, а не
// `test.skip` внутри спеки: без стенда сценарий не собирается вовсе и не
// попадает в отчёт ни успехом, ни пропуском.
const FULL_FLOW_SPEC = /full-flow\.spec\.ts$/;
// Managed-access mutations require the same real worker/directory stand, but
// retain both viewport projects. e2e-playwright explicitly owns both specs.
const ACCESS_GRANTS_SPEC = /access-grants\.spec\.ts$/;
const BRANDING_SPEC = /settings-branding\.spec\.ts$/;
// This file owns both viewport cases; run it once to respect the real shared
// TCP-peer login budget rather than duplicating it across viewport projects.
const LOCAL_LOGIN_SPEC = /local-login\.spec\.ts$/;
const FULL_STACK = process.env.E2E_FULL_STACK === '1';
const RUN_FORMS_SPEC = /run-forms\.spec\.ts$/;
const RUN_FORMS_PHASE =
  FULL_STACK &&
  [
    'prepare',
    'resume',
    'confirmation-prepare',
    'confirmation-resume',
    'confirmation-contact',
  ].includes(process.env.E2E_FORM_PHASE ?? '');

/**
 * Smoke против уже поднятого продуктового окружения (api отдаёт собранный
 * SPA сам). Окружение поднимает `make e2e` или джоба `e2e`
 * .gitlab-ci.yml — конфиг сервер не запускает и не останавливает.
 */
export default defineConfig({
  testDir: './e2e',
  // Каждый сценарий начинается с живого входа через Keycloak и проходит
  // несколько экранов; на загруженном раннере 30-секундный лимит Playwright
  // по умолчанию исчерпывался до последнего утверждения (people, sources,
  // settings-group-role-mapping падали с «Test timeout of 30000ms exceeded»).
  timeout: 90_000,
  fullyParallel: true,
  // Bound browsers for ci-large (8 GiB), not the host's CPU count (16 workers).
  ...(process.env.CI ? { workers: 2 } : {}),
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 1 : 0,
  // CI uploads test-results as the sole attachment store. HTML copies traces
  // and screenshots into report/data, doubling the same failure evidence.
  reporter: process.env.CI
    ? [['list'], ['junit', { outputFile: 'playwright-report/results.xml' }]]
    : [['list'], ['html', { open: 'never', outputFolder: 'playwright-report' }]],
  use: {
    baseURL: process.env.E2E_BASE_URL ?? 'http://localhost:8080',
    // Язык по умолчанию берётся из navigator.language (см. I18nProvider);
    // фиксируем ru, чтобы утверждения в спеках не зависели от локали раннера.
    locale: 'ru-RU',
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    // Failure traces include screenshots and DOM/actions; per-context videos
    // (including Axe's temporary contexts) exhausted the CI artifact upload.
    video: 'off',
  },
  projects: [
    {
      name: 'desktop',
      testIgnore: [
        ...(FULL_STACK ? [] : [FULL_FLOW_SPEC, ACCESS_GRANTS_SPEC]),
        ...(RUN_FORMS_PHASE ? [] : [RUN_FORMS_SPEC]),
      ],
      use: { ...devices['Desktop Chrome'], viewport: { width: 1280, height: 800 } },
    },
    {
      name: 'narrow',
      testIgnore: [
        FULL_FLOW_SPEC,
        BRANDING_SPEC,
        LOCAL_LOGIN_SPEC,
        ...(FULL_STACK ? [] : [ACCESS_GRANTS_SPEC]),
        ...(RUN_FORMS_PHASE ? [] : [RUN_FORMS_SPEC]),
      ],
      use: { ...devices['Desktop Chrome'], viewport: { width: 390, height: 844 } },
    },
    // Chromium happens not to reuse a cached pre-login `401` for
    // `/api/auth/me` after a successful sign-in; Firefox does, by default,
    // which is how the real defect (a cached `401` outliving a successful
    // login) reached production undetected — every existing test ran only
    // against Chromium. Only `oidc-login.spec.ts` runs here: it is the
    // login-then-render-identity flow this class of defect breaks, and the
    // CI image (`mcr.microsoft.com/playwright:v1.62.1-noble`) already ships
    // a matching Firefox build, same as Chromium (Makefile's `e2e` target
    // also asks for it via `playwright install --with-deps chromium
    // firefox`).
    {
      name: 'firefox-oidc-login',
      testMatch: /oidc-login\.spec\.ts$/,
      use: { ...devices['Desktop Firefox'], viewport: { width: 1280, height: 800 } },
    },
  ],
});
