import { expect, test, type Page } from '@playwright/test';
import type { AccessEntry, Me, PersonDetail } from '../src/api';
import { mockBranding } from './branding-fixtures';
import { mockAuth } from './auth-fixtures';

// Пиксельные эталоны детерминированных состояний интерфейса. Сравнение идёт
// только в pinned-образе `mcr.microsoft.com/playwright:v1.62.1-noble`: шрифты и
// антиалиасинг хост-машины отличаются. Эталоны обновляются только внутри
// pinned-образа против уже готового SPA (mock API подменяет исключительно
// ответы `/api`); CI запускает сравнение с E2E_VISUAL=1 в том же образе.
//
// Данные — синтетические и мокнутые (тот же приём, что в mobile-overflow.spec.ts):
// реальные сиды делят параллельный прогон между спеками, а эталон обязан
// зависеть только от кода интерфейса. Фиксируются все входы рендера: язык и
// тема ставятся до первого рендера, время — UTC, анимации отключены опцией
// скриншота, а ответы API полностью заданы ниже. Настоящий OIDC/API-стек
// проверяет accessibility-спека, здесь предмет — отрисовка.

const E2E_VISUAL = process.env.E2E_VISUAL === '1';

const PROFILE = {
  subject: 'e2e-visual',
  display_name: 'E2E Admin',
  role: 'urm-admin',
  permissions: [
    'people.read',
    'people.manage',
    'sources.manage',
    'access.read',
    'templates.publish',
    'runs.read',
    'audit.read',
    'access.manage',
  ],
} satisfies Me;

const SOURCE_ID = '11111111-1111-1111-1111-111111111111';
const ACCOUNT_EXTERNAL_ID = 'uid=e2e-person-01,ou=people,dc=example,dc=test';

/** Каталог действий: палитра конструктора показывает действия, а не ошибку. */
const ACTIONS = [
  {
    package: 'directory.ldap',
    name: 'directory.ldap.create_user',
    provider_kinds: ['ldap'],
    inputs_schema: { type: 'object', properties: {} },
    outputs_schema: { type: 'object', properties: {} },
  },
];

const SOURCES = [
  {
    id: SOURCE_ID,
    name: 'e2e.people.primary',
    kind: 'ldap',
    config: {},
    can_create_person: true,
    created_at: '2026-01-01T09:00:00Z',
    updated_at: '2026-01-02T09:00:00Z',
    sync_requested_at: null,
  },
];

const PEOPLE = {
  items: [
    {
      id: 'p-01',
      display_name: 'E2E Person 01',
      created_at: '2026-01-01T09:00:00Z',
      primary_source_id: SOURCE_ID,
      primary_source_name: 'e2e.people.primary',
      retired_at: null,
    },
    {
      id: 'p-02',
      display_name: 'E2E Person 02',
      created_at: '2026-01-02T09:30:00Z',
      primary_source_id: SOURCE_ID,
      primary_source_name: 'e2e.people.primary',
      retired_at: null,
    },
  ],
  limit: 20,
  offset: 0,
  total: 2,
};

const PERSON = {
  id: 'p-01',
  display_name: 'E2E Person 01',
  created_at: '2026-01-01T09:00:00Z',
  primary_source_id: SOURCE_ID,
  primary_source_name: 'e2e.people.primary',
  retirement: null,
  accounts: [
    {
      id: 'a-01',
      source_id: SOURCE_ID,
      source_name: 'e2e.people.primary',
      external_id: ACCOUNT_EXTERNAL_ID,
      attributes: { distinguishedName: ACCOUNT_EXTERNAL_ID },
      capabilities: { reset_password: true, disable: true },
      management_available: false,
      absent_since: null,
      groups: [{ id: 'g-01', external_id: 'e2e-people-admins' }],
    },
  ],
} satisfies PersonDetail;

const OBSERVED_ACCESS = {
  id: 'a-01:g-01',
  person_id: PERSON.id,
  person_name: PERSON.display_name,
  account_id: 'a-01',
  account_name: 'e2e-person-01',
  account_external_id: ACCOUNT_EXTERNAL_ID,
  source_id: SOURCE_ID,
  source_name: 'e2e.people.primary',
  group_id: 'g-01',
  group_name: 'e2e-people-admins',
  group_external_id: 'e2e-people-admins',
  observed: true,
  observed_at: '2026-09-27T11:00:00Z',
  account_absent_since: null,
  management_available: false,
  management_unavailable_reason: 'the source does not allow writes',
  active_grant_count: 0,
  grant: null,
} satisfies AccessEntry;

// Старые координаты в опубликованном графе не должны мешать автораскладке.
const PROCESS_NAME = 'e2e-visual-process';
const PROCESS_BODY = {
  schema_version: 1,
  start: 'start',
  nodes: [
    {
      id: 'start',
      type: 'action',
      action: 'directory.ldap.create_user',
      inputs: {},
      ui: { x: 0, y: 0 },
    },
    { id: 'check', type: 'condition', ui: { x: 296, y: 0 } },
    { id: 'report', type: 'set', values: { note: 'проверено' }, ui: { x: 296, y: 120 } },
  ],
  edges: [
    { from: 'start', to: 'check' },
    { from: 'check', to: 'report', when: 'steps.start.exists' },
    { from: 'check', to: null },
    { from: 'report', to: null },
  ],
};

/** Синтетический backend. Матчер по pathname, как в mobile-overflow.spec.ts:
 * в vite dev так не перехватываются модули приложения под `/src/api/*.ts`. */
async function mockDeterministicApi(page: Page): Promise<void> {
  await page.route(
    (url) => url.pathname === '/version',
    (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: '{"name":"urm","version":"0.1.0","revision":"e2e","built_at":"2026-09-27T12:00:00Z"}',
      }),
  );
  await page.route(
    (url) => url.pathname.startsWith('/api/'),
    async (route) => {
      const path = new URL(route.request().url()).pathname;
      let body: unknown = null;
      if (path === '/api/auth/me') body = PROFILE;
      else if (path === '/api/people') body = PEOPLE;
      else if (path === '/api/sources') body = SOURCES;
      else if (path === '/api/actions') body = ACTIONS;
      else if (path === '/api/reports/dead-accounts') body = { items: [], total: 2 };
      else if (
        path === '/api/reports/access-grants' &&
        new URL(route.request().url()).searchParams.get('state') !== 'approaching'
      )
        // Как API: отчёт фильтрует по state; в эталоне есть только истекающий доступ.
        body = { items: [], total: 0 };
      else if (path === '/api/reports/access-grants')
        body = {
          items: [
            {
              id: 'grant-1',
              person_id: 'p-01',
              person_name: 'E2E Person 01',
              account_id: 'a-01',
              account_external_id: 'uid=e2e-person-01',
              login: 'e2e-person-01',
              group_id: 'g-01',
              group_external_id: 'cn=e2e-people-admins',
              source_id: SOURCE_ID,
              source_name: 'e2e.people.primary',
              granted_at: '2026-09-20T12:00:00Z',
              expires_at: '2026-10-01T12:00:00Z',
              notice_policy: { stages: [] },
              state: 'active',
              apply_state: 'failed',
              applied_at: null,
              apply_error: 'directory unavailable',
              revoked_at: null,
              revoke_reason: null,
              membership_removed_at: null,
              remove_error: null,
            },
          ],
          total: 1,
        };
      else if (path === '/api/runs')
        body = {
          items: [
            {
              id: 'run-1',
              temporal_workflow_id: 'e2e-run',
              temporal_run_id: 'e2e-attempt',
              workflow_type: 'urm.run-template',
              source_id: null,
              source_name: null,
              is_dry_run: false,
              template_name: 'onboarding',
              template_revision: 1,
              template_run_request_id: 'request-1',
              schedule_id: null,
              status: 'failed',
              started_at: '2026-09-27T11:00:00Z',
              finished_at: '2026-09-27T11:01:00Z',
              error: 'directory unavailable',
              cancel_requested_at: null,
              cancel_requested_by: null,
            },
          ],
          total: 1,
          limit: 40,
          offset: 0,
        };
      else if (path === `/api/templates/${PROCESS_NAME}`)
        body = {
          name: PROCESS_NAME,
          revision: 1,
          published: true,
          body: PROCESS_BODY,
          execution_manifest: {
            state: 'pinned',
            actions: [],
            launch_form: { type: 'object', properties: {}, additionalProperties: false },
            launch_form_origin: { kind: 'inline' },
            late_forms: {},
            late_form_origins: {},
          },
          updated_at: '2026-09-20T09:00:00Z',
        };
      else if (path === `/api/templates/${PROCESS_NAME}/schedules`) body = { items: [] };
      else if (path === '/api/access')
        body = {
          items: [OBSERVED_ACCESS],
          total: 1,
          limit: 25,
          offset: 0,
          sources: [{ id: SOURCE_ID, name: 'e2e.people.primary' }],
        };
      else if (/^\/api\/people\/[^/]+$/.test(path)) body = PERSON;
      else if (path === '/api/people/p-01/grants' || path === '/api/audit/events')
        body = { items: [], total: 0, limit: 100, offset: 0 };
      if (body === null) {
        await route.fulfill({ status: 404, contentType: 'application/json', body: '{}' });
        return;
      }
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(body),
      });
    },
  );
}

test.describe('визуальные эталоны', () => {
  test.skip(!E2E_VISUAL, 'сравнение эталонов идёт только в pinned-образе CI через E2E_VISUAL=1'); // NOSONAR: растеризация хоста не совпадает с закреплённым образом CI.

  // Даты в данных рендерятся в UTC: иначе эталон зависит от таймзоны хоста.
  test.use({ timezoneId: 'UTC' });

  test.beforeEach(async ({ page }, testInfo) => {
    await page.clock.install({ time: new Date('2026-09-27T12:00:00Z') });
    if (testInfo.project.name === 'desktop') {
      await page.setViewportSize({ width: 1440, height: 1000 });
    }
    await page.addInitScript(() => {
      localStorage.setItem('urm.language', 'ru');
      localStorage.setItem('urm.theme', 'light');
    });
    await mockDeterministicApi(page);
    await mockBranding(page);
    await mockAuth(page);
  });

  test('обзор', async ({ page }) => {
    await page.goto('/');
    await expect(page.getByRole('heading', { name: 'Оперативный обзор', level: 1 })).toBeVisible();
    await expect(page.getByRole('heading', { name: 'E2E Person 01', level: 2 })).toBeVisible();
    await expect(page).toHaveScreenshot('overview.png', { fullPage: true });
  });

  test('список людей', async ({ page }) => {
    await page.goto('/people');
    await expect(page.getByRole('heading', { name: 'Люди', level: 1 })).toBeVisible();
    await expect(page.getByRole('link', { name: /E2E Person 01/ })).toBeVisible();
    await expect(page).toHaveScreenshot('people.png', { fullPage: true, maxDiffPixelRatio: 0.002 });
  });

  test('карточка человека', async ({ page }) => {
    await page.goto('/people/p-01');
    await expect(page.getByRole('heading', { name: PERSON.display_name })).toBeVisible();
    await expect(page.getByText('e2e.people.primary', { exact: true }).first()).toBeVisible();
    await expect(
      page.getByRole('heading', { name: 'e2e-people-admins', exact: true }),
    ).toBeVisible();
    await expect(page.getByText('Срок неизвестен', { exact: true })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Выдать доступ', exact: true })).toHaveCount(0);
    // This profile lacks runs.start: read access and access.manage alone cannot launch a process.
    await expect(page.getByRole('button', { name: 'Запустить процесс', exact: true })).toHaveCount(
      0,
    );
    await expect(page).toHaveScreenshot('person.png', { fullPage: true, maxDiffPixelRatio: 0.002 });
  });

  test('конструктор процесса', async ({ page }) => {
    await page.goto(`/processes/${PROCESS_NAME}`);
    await expect(page.getByRole('heading', { name: PROCESS_NAME })).toBeVisible();
    // Текущий опубликованный процесс открывается на редактируемом холсте.
    await expect(page.getByRole('application', { name: 'Холст процесса' })).toBeVisible();
    await expect(page.getByTestId('canvas-node-start')).toBeVisible();
    // Кадр вписывается после первого измерения: без ожидания снимок ловит
    // случайный масштаб и эталон расходится.
    await expect(page.getByTestId('canvas')).toHaveAttribute('data-fitted', 'true');
    // Холст — плотная сетка текста: растеризация на разных раннерах расходится
    // на десятые доли процента (измерено 0.11 % на 1440×1193). Допуск 0.2 %
    // гасит разницу железа, но ловит реальные изменения вёрстки и данных.
    await expect(page).toHaveScreenshot('process.png', {
      fullPage: true,
      maxDiffPixelRatio: 0.002,
    });
  });

  test('canvas search keeps a visible keyboard focus indicator', async ({ page }) => {
    await page.goto(`/processes/${PROCESS_NAME}`);
    const canvas = page.getByRole('application', { name: 'Холст процесса' });
    await expect(page.getByTestId('canvas')).toHaveAttribute('data-fitted', 'true');
    await canvas.focus();
    await page.keyboard.press('Control+f');
    const search = page.getByTestId('graph-search-input');
    await expect(search).toBeFocused();
    await expect
      .poll(() => search.evaluate((element) => getComputedStyle(element).boxShadow))
      .not.toBe('none');
    await page.keyboard.press('Escape');
    await expect(search).toBeHidden();
  });

  for (const theme of ['light', 'dark']) {
    test(`native touch pinch keeps published node positions (${theme})`, async ({ page }) => {
      await page.goto(`/processes/${PROCESS_NAME}`);
      if (theme === 'dark') {
        await page.locator('header [aria-haspopup=menu]').click();
        await page.getByRole('menuitem', { name: 'Включить тёмную тему', exact: true }).click();
      }
      await expect(page.locator('html')).toHaveClass(theme === 'dark' ? /dark/ : /light/);
      const canvas = page.getByTestId('canvas');
      await expect(canvas).toHaveAttribute('data-fitted', 'true');
      await canvas.scrollIntoViewIfNeeded();
      const frame = () =>
        canvas.evaluate((element) => {
          const world = element.querySelector<HTMLElement>('[data-canvas-world]');
          if (!world) throw new Error('Canvas world missing');
          const matrix = new DOMMatrix(getComputedStyle(world).transform);
          return {
            zoom: matrix.a,
            positions: [
              ...world.querySelectorAll<HTMLElement>('[data-testid^="canvas-node-"]'),
            ].map((node) => ({
              id: node.dataset.testid,
              x: node.parentElement?.style.left,
              y: node.parentElement?.style.top,
            })),
          };
        });
      const before = await frame();
      expect(before.positions.length).toBeGreaterThan(0);
      const center = await canvas.evaluate((element) => {
        const rect = element.getBoundingClientRect();
        const x = rect.left + rect.width / 2;
        for (let y = rect.top + 30; y < Math.min(rect.bottom, innerHeight) - 30; y += 20) {
          if (
            [x - 85, x - 40, x + 40, x + 85].every(
              (at) => document.elementFromPoint(at, y) === element,
            )
          ) {
            return { x, y };
          }
        }
        throw new Error('No visible blank strip for native pinch');
      });
      const cdp = await page.context().newCDPSession(page);
      try {
        await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 2 });
        const points = (spread: number) => [
          { x: center.x - spread, y: center.y, id: 1, radiusX: 1, radiusY: 1 },
          { x: center.x + spread, y: center.y, id: 2, radiusX: 1, radiusY: 1 },
        ];
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: points(40) });
        await expect(canvas).toHaveClass(/cursor-grabbing/);
        for (const spread of [50, 65, 85]) {
          await cdp.send('Input.dispatchTouchEvent', {
            type: 'touchMove',
            touchPoints: points(spread),
          });
        }
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
        await expect(canvas).not.toHaveClass(/cursor-grabbing/);
        const after = await frame();
        expect(after.zoom).toBeCloseTo(Math.min(2, (before.zoom * 170) / 80), 5);
        expect(after.positions.length).toBeGreaterThan(0);
        for (const node of after.positions) {
          expect(before.positions.find((original) => original.id === node.id)).toEqual(node);
        }
      } finally {
        await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
        await cdp.detach();
      }
    });
  }
});
