import { expect, test, type Page } from '@playwright/test';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import { publishCurrentProcess } from './process-fixtures';

const SECTIONS = [
  ['overview', '/'],
  ['people', '/people'],
  ['notifications', '/notifications'],
  ['processes', '/processes'],
  ['runs', '/runs'],
  ['reports', '/reports'],
  ['reports-inactive', '/reports?report=inactive'],
  ['audit', '/audit'],
  ['sources', '/sources'],
  ['secrets', '/secrets'],
  ['settings', '/settings'],
] as const;

function processBody() {
  const labels = [
    'Задать имя',
    'Задать отдел',
    'Выбрать группу',
    'Записать срок',
    'Подготовить результат',
    'Завершить',
  ];
  return {
    schema_version: 1,
    launch_form: {
      kind: 'inline',
      schema: {
        type: 'object',
        title: 'Форма UI-стенда',
        properties: {},
        required: [],
        additionalProperties: false,
      },
    },
    start: 'step-0',
    nodes: labels.map((name, index) => ({
      id: `step-${index}`,
      name,
      type: 'set',
      values: { note: 'Изолированная UI-фикстура' },
      ui: { x: index * 296, y: index % 2 === 0 ? 0 : 120 },
    })),
    edges: labels.slice(1).map((_, index) => ({ from: `step-${index}`, to: `step-${index + 1}` })),
  };
}

async function assertReady(page: Page) {
  await expect(page.getByRole('heading', { level: 1 })).toHaveCount(1);
  await expect(page.getByRole('heading', { level: 1 })).toBeVisible();
  await expect(page.locator('main [aria-busy="true"]')).toHaveCount(0);
}

for (const theme of ['light', 'dark'] as const) {
  test(`real OIDC workspaces reflow, keep their identity and render loaded content (${theme})`, async ({
    page,
  }, info) => {
    await page.addInitScript((mode) => {
      localStorage.setItem('urm.language', 'ru');
      localStorage.setItem('urm.theme', mode);
    }, theme);
    await page.setViewportSize({
      width: info.project.name === 'narrow' ? 390 : 1440,
      height: info.project.name === 'narrow' ? 844 : 1000,
    });
    const errors: string[] = [];
    page.on('pageerror', (error) => errors.push(error.message));
    const callback = await signInAtKeycloak(
      page,
      'e2e-admin',
      process.env.HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD ?? '',
    );
    expect(callback.status()).toBe(303);
    await page.waitForURL('**/');

    const stamp = `${info.project.name}-${theme}-${Date.now()}`;
    const draft = `e2e-workspace-draft-${stamp}`;
    const published = `e2e-workspace-published-${stamp}`;
    for (const name of [draft, published]) {
      expect(
        (
          await page.request.post('/api/templates', { data: { name, body: processBody() } })
        ).status(),
      ).toBe(201);
    }
    await publishCurrentProcess(page, published);
    const people = await (await page.request.get('/api/people?q=E2E%20Person%2002')).json();
    const runs = await (await page.request.get('/api/runs?limit=100')).json();
    const seededRun = runs.items.find(
      (run: { temporal_run_id: string }) => run.temporal_run_id === 'e2e-runs-seed-1',
    );
    expect(people.items).toHaveLength(1);
    expect(seededRun).toBeDefined();
    const routes = [
      ...SECTIONS,
      ['person-detail', `/people/${people.items[0].id}`],
      ['run-detail', `/runs/${seededRun.id}`],
      ['process-draft', `/processes/${draft}`],
      ['process-published', `/processes/${published}`],
    ];
    const proof = [];
    for (const [slug, path] of routes) {
      await page.goto(path!);
      await assertReady(page);
      if (slug === 'people')
        await expect(page.getByText('E2E Person 01', { exact: true })).toBeVisible();
      if (slug === 'person-detail')
        await expect(page.getByText('Срок неизвестен').first()).toBeVisible();
      if (slug === 'run-detail') await expect(page.getByTestId('run-timeline')).toBeVisible();
      if (slug?.startsWith('process-')) {
        if (info.project.name === 'desktop')
          await expect(page.getByTestId('canvas')).toHaveAttribute('data-fitted', 'true');
        else await expect(page.getByRole('heading', { name: 'Блоки по порядку' })).toBeVisible();
      }
      const dimensions = await page.evaluate(() => ({
        width: innerWidth,
        document: document.documentElement.scrollWidth,
        body: document.body.scrollWidth,
      }));
      expect(dimensions.document, path).toBeLessThanOrEqual(dimensions.width);
      expect(dimensions.body, path).toBeLessThanOrEqual(dimensions.width);
      proof.push({
        slug,
        path,
        heading: await page.getByRole('heading', { level: 1 }).innerText(),
        ...dimensions,
      });
      await page.screenshot({
        path: info.outputPath(`${slug}-${theme}.png`),
        fullPage: true,
        animations: 'disabled',
      });
      if (info.project.name === 'narrow') {
        await page.setViewportSize({ width: 320, height: 844 });
        const width = await page.evaluate(() => document.documentElement.scrollWidth);
        expect(width, `${path} at 320px`).toBeLessThanOrEqual(320);
        await page.setViewportSize({ width: 390, height: 844 });
      }
    }
    expect(errors).toEqual([]);
    await info.attach('workspace-proof.json', {
      body: JSON.stringify(
        {
          source: 'Real isolated API and private OIDC; fixture read models, no worker execution',
          theme,
          project: info.project.name,
          routes: proof,
          pageErrors: errors,
        },
        null,
        2,
      ),
      contentType: 'application/json',
    });
  });
}
