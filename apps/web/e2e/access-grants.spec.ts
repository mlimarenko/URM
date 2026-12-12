import { createHash, randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { expect, test, type Locator, type Page } from '@playwright/test';
import type {
  AccessGrant,
  DirectoryGroup,
  Page as ApiPage,
  PersonDetail,
  PersonSummary,
  ProcessBody,
  RunDetail,
  RunSummary,
} from '../src/api';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import type { Components } from '../src/api/generated/schema';
import { accessExpiry } from '../src/test/access-fixtures';
import { localDateTime, publishCurrentProcess } from './process-fixtures';

type TemplateRunRequest = Components['schemas']['TemplateRunRequest'];
type AdmissionIdentity = Pick<
  RunSummary,
  | 'workflow_type'
  | 'template_name'
  | 'template_revision'
  | 'template_run_request_id'
  | 'is_dry_run'
  | 'temporal_workflow_id'
>;

// Collected only on the real e2e-temporal stand, in both viewport projects.
// Reuse its canonical onboarding bindings, never seed a grant or emulate a worker.
const ONBOARDING = JSON.parse(
  readFileSync(new URL('../../../templates/onboarding.json', import.meta.url), 'utf8'),
) as ProcessBody;
const REVOKE = JSON.parse(
  readFileSync(new URL('../../../templates/access-revoke.json', import.meta.url), 'utf8'),
) as ProcessBody;

function validateLaunchContract(
  body: ProcessBody,
  required: string[],
  actions: Record<string, string>,
) {
  const launch = body.launch_form;
  if (launch?.kind !== 'inline') throw new Error('Access fixture must own an inline launch form');
  const { schema } = launch;
  if (typeof schema.title !== 'string' || !schema.title.trim() || schema.title.length > 160)
    throw new Error('Access fixture requires an explicit nonblank launch-form title');
  expect(schema.type).toBe('object');
  expect(schema.additionalProperties).toBe(false);
  expect(schema.required).toEqual(required);
  const properties = schema.properties as Record<string, { title?: unknown }>;
  expect(Object.keys(properties)).toEqual(required);
  for (const field of required) {
    if (typeof properties[field]?.title !== 'string' || !properties[field]?.title)
      throw new Error(`Access fixture field ${field} requires an explicit title`);
  }
  const confirmation = body.nodes.find((node) => node.id === 'confirm_identity');
  expect(body.start).toBe(confirmation ? 'confirm_identity' : Object.keys(actions)[0]);
  expect(body.nodes.map((node) => node.id)).toEqual([
    ...(confirmation ? ['confirm_identity'] : []),
    ...Object.keys(actions),
  ]);
  for (const node of body.nodes) {
    if (node.id === 'confirm_identity' && node.type === 'form') {
      expect(node.checks?.map((check) => check.id)).toEqual(['directory_identity']);
      continue;
    }
    if (node.type !== 'action' || node.action !== actions[node.id])
      throw new Error(`Access fixture action ${node.id} changed its execution contract`);
  }
}

validateLaunchContract(REVOKE, ['person_id', 'grant_id'], { revoke_groups: 'access.revoke' });

function standInputs() {
  const source = process.env.E2E_DIRECTORY_SOURCE;
  const groupDn = process.env.E2E_DEFAULT_GROUP;
  const password = process.env.E2E_SYNTHETIC_PASSWORD;
  if (source !== 'e2e-temporal-samba' || !groupDn?.endsWith(',DC=urm,DC=test') || !password)
    throw new Error(
      'Managed-access E2E requires the isolated Samba source, group and synthetic password',
    );
  return { source, groupDn, password };
}

function grantProcess(name: string, finite: boolean): ProcessBody {
  const launch = ONBOARDING.launch_form;
  if (launch?.kind !== 'inline') throw new Error('Canonical onboarding must own an inline form');
  const fields = [
    'directory_source',
    'login',
    'given_name',
    'surname',
    'mail_domain',
    'mail',
    'initial_password',
    'group_id',
    ...(finite ? ['expires_at'] : []),
  ];
  const properties = launch.schema.properties as Record<string, unknown>;
  const confirmation = ONBOARDING.nodes.find((node) => node.id === 'confirm_identity');
  if (confirmation?.type !== 'form') throw new Error('Canonical confirmation form is missing');
  const directoryCheck = confirmation.checks?.find((check) => check.id === 'directory_identity');
  if (!directoryCheck) throw new Error('Canonical directory identity check is missing');
  // This fixture exercises directory managed access, not mailbox creation.
  // Keep its authoritative directory confirmation before every mutation.
  const nodes = [
    { ...confirmation, checks: [directoryCheck] },
    ...['create_account', 'resolve_account', 'grant_access'].map((id) => {
      const node = ONBOARDING.nodes.find((item) => item.id === id);
      if (node?.type !== 'action') throw new Error(`Canonical onboarding action ${id} is missing`);
      return {
        ...node,
        on_fail: 'fail' as const,
        inputs: {
          ...node.inputs,
          ...(id === 'grant_access' && !finite ? { expires_at: null } : {}),
        },
      };
    }),
  ];
  return {
    schema_version: 1,
    launch_form: {
      kind: 'inline',
      schema: {
        type: 'object',
        title: name,
        additionalProperties: false,
        required: fields,
        'x-urm-order': fields,
        properties: Object.fromEntries(
          fields.map((field) => {
            const property = properties[field];
            if (!property) throw new Error(`Canonical onboarding field ${field} is missing`);
            // Machine-name labels keep the browser fixture independent of translations;
            // format/writeOnly remain canonical, including secret-field handling.
            return [field, { ...(property as Record<string, unknown>), title: field }];
          }),
        ),
      },
    },
    start: 'confirm_identity',
    nodes,
    edges: [
      { from: 'confirm_identity', to: 'create_account' },
      { from: 'create_account', to: 'resolve_account' },
      { from: 'resolve_account', to: 'grant_access' },
      { from: 'grant_access', to: null },
    ],
  };
}

async function publish(page: Page, name: string, body: ProcessBody) {
  expect((await page.request.post('/api/templates', { data: { name, body } })).status()).toBe(201);
  await publishCurrentProcess(page, name);
}

interface LaunchSelections {
  group?: DirectoryGroup;
  person?: Pick<PersonDetail, 'id' | 'display_name'>;
  grant?: Pick<AccessGrant, 'id' | 'group_id'>;
}

async function selectVisibleOption(page: Page, control: Locator, text: string) {
  await control.click();
  const option = page.getByRole('option').filter({ has: page.getByText(text, { exact: true }) });
  await expect(option).toHaveCount(1);
  await option.click();
  await expect(control).toContainText(text);
}

async function selectEntity(
  page: Page,
  control: Locator,
  field: 'group_id' | 'person_id',
  id: string,
  query: string,
  display: string,
) {
  // The hidden control anchors its visible widget; it is never filled or changed.
  if ((await control.getAttribute('readonly')) !== null || (await control.inputValue()) === id) {
    await expect(control).toHaveValue(id);
    return;
  }
  const widget = control.locator('..');
  await widget
    .getByRole('button', {
      name:
        field === 'person_id'
          ? /^(Выберите сотрудников…|Добавить сотрудника)$/
          : /^(Выберите группу доступа…|Выберите группы доступа…|Добавить группу доступа)$/,
    })
    .click();
  const picker = page.getByRole('dialog').last();
  await picker
    .getByPlaceholder(
      field === 'person_id' ? 'Поиск по имени, логину, почте…' : 'Поиск группы по названию…',
    )
    .fill(query);
  const row = picker.getByRole('button').filter({ has: page.getByText(display, { exact: true }) });
  await expect(row).toHaveCount(1);
  await row.click();
  await picker.getByRole('button', { name: 'Готово', exact: true }).click();
  await expect(control).toHaveValue(id);
  await expect(widget.getByText(display, { exact: true })).toBeVisible();
}

async function launchProcess(
  page: Page,
  name: string,
  variables: Record<string, string>,
  body: ProcessBody,
  selections: LaunchSelections,
): Promise<TemplateRunRequest> {
  await page.getByRole('button', { name: 'Запустить процесс', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name, exact: true }).click();
  const form = page.getByRole('dialog');
  const definition = body.launch_form;
  if (definition?.kind !== 'inline') throw new Error('Access fixture launch form is unavailable');
  const fields = definition.schema.properties as Record<string, { title: string }>;
  for (const [field, value] of Object.entries(variables)) {
    const label = fields[field]?.title;
    if (!label) throw new Error(`Access fixture launch field ${field} is unavailable`);
    const control = form.locator(`[data-form-field="${field}"]`);
    if (field === 'directory_source') {
      await selectVisibleOption(page, control, value);
    } else if (field === 'group_id') {
      const group = selections.group;
      if (group?.id !== value) throw new Error('Expected group selection metadata is missing');
      const display =
        group.display_name !== group.external_id
          ? group.display_name
          : (/^CN=([^,]+)/i.exec(group.external_id)?.[1] ?? group.external_id);
      await selectEntity(page, control, field, value, group.external_id, display);
    } else if (field === 'person_id') {
      const person = selections.person;
      if (person?.id !== value) throw new Error('Expected person selection metadata is missing');
      await selectEntity(page, control, field, value, person.display_name, person.display_name);
    } else if (field === 'grant_id') {
      const grant = selections.grant;
      if (grant?.id !== value) throw new Error('Expected grant selection metadata is missing');
      await selectVisibleOption(page, control, grant.group_id);
    } else if ((await control.getAttribute('type')) === 'datetime-local') {
      await control.fill(await localDateTime(page, value));
    } else {
      await control.fill(value);
    }
  }
  const pending = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      new URL(response.url()).pathname === `/api/templates/${name}/run`,
  );
  await form.getByRole('button', { name: 'Запустить', exact: true }).click();
  const confirmation = page.getByRole('dialog');
  await confirmation.getByRole('textbox', { name: /Введите «запустить»/ }).fill('запустить');
  await confirmation.getByRole('button', { name: 'Подтвердить запуск', exact: true }).click();
  const response = await pending;
  expect(response.status()).toBe(202);
  const submitted = response.request().postDataJSON() as {
    variables: Record<string, string>;
    expected_revision: number;
  };
  // Secret values must never reach an assertion diagnostic.
  const { initial_password: actualSecret, ...actual } = submitted.variables;
  const { initial_password: expectedSecret, ...expected } = variables;
  expect(actual).toEqual(expected);
  if (expectedSecret !== undefined)
    expect(
      createHash('sha256')
        .update(actualSecret ?? '')
        .digest('hex'),
    ).toBe(createHash('sha256').update(expectedSecret).digest('hex'));
  else {
    const secretAbsent = actualSecret === undefined;
    expect(secretAbsent).toBe(true);
  }
  expect(submitted.expected_revision).toBeGreaterThan(0);
  const request = (await response.json()) as TemplateRunRequest;
  expect(request.status).toBe('pending');
  expect(request.dry_run).toBe(false);
  expect(request.template_name).toBe(name);
  expect(request.template_revision).toBe(submitted.expected_revision);
  expect(typeof request.id).toBe('string');
  expect(request.id.trim().length).toBeGreaterThan(0);
  return request;
}

function belongsToRequest(
  run: AdmissionIdentity,
  request: Pick<TemplateRunRequest, 'id' | 'template_name' | 'template_revision'>,
): boolean {
  return (
    run.workflow_type === 'urm.run-template' &&
    run.template_name === request.template_name &&
    run.template_revision === request.template_revision &&
    run.template_run_request_id === request.id &&
    run.is_dry_run === false &&
    run.temporal_workflow_id === `template-run-${request.id}`
  );
}

// A same-name/revision run from another request must never satisfy admission.
test('access admission identifies the exact request and execution kind', () => {
  const admissionRequest = {
    id: 'request-one',
    template_name: 'access-fixture',
    template_revision: 1,
  };
  const admissionRun: AdmissionIdentity = {
    workflow_type: 'urm.run-template',
    template_name: 'access-fixture',
    template_revision: 1,
    template_run_request_id: 'request-one',
    is_dry_run: false,
    temporal_workflow_id: 'template-run-request-one',
  };
  expect(belongsToRequest(admissionRun, admissionRequest)).toBe(true);
  expect(
    belongsToRequest({ ...admissionRun, template_run_request_id: 'request-two' }, admissionRequest),
  ).toBe(false);
  expect(
    belongsToRequest(
      { ...admissionRun, temporal_workflow_id: 'template-run-request-two' },
      admissionRequest,
    ),
  ).toBe(false);
  expect(belongsToRequest({ ...admissionRun, template_revision: 2 }, admissionRequest)).toBe(false);
  expect(
    belongsToRequest({ ...admissionRun, template_name: 'another-process' }, admissionRequest),
  ).toBe(false);
  expect(
    belongsToRequest(
      { ...admissionRun, workflow_type: 'urm.person-offboarding' },
      admissionRequest,
    ),
  ).toBe(false);
  expect(belongsToRequest({ ...admissionRun, is_dry_run: true }, admissionRequest)).toBe(false);
});

async function admittedRun(page: Page, request: TemplateRunRequest): Promise<RunSummary['id']> {
  let runId: RunSummary['id'] | undefined;
  await expect
    .poll(
      async () => {
        const response = await page.request.get('/api/runs', {
          params: { workflow_type: 'urm.run-template', limit: 100 },
        });
        expect(response.status()).toBe(200);
        const runs = (await response.json()) as ApiPage<RunSummary>;
        const matches = runs.items.filter((item) => belongsToRequest(item, request));
        if (matches.length === 0) return false;
        expect(matches).toHaveLength(1);
        const run = matches[0];
        if (!run) return false;
        if (['failed', 'canceled'].includes(run.status))
          throw new Error(`Access run ${run.id} ended ${run.status} during admission`);
        runId = run.id;
        return true;
      },
      {
        timeout: 5000,
        message: 'The isolated worker must admit the exact accepted access request',
      },
    )
    .toBe(true);
  if (!runId) throw new Error('Admitted access request has no run ID');
  return runId;
}

async function completedProcess(page: Page, runId: RunSummary['id']): Promise<RunDetail> {
  let detail: RunDetail | undefined;
  await expect
    .poll(
      async () => {
        const response = await page.request.get(`/api/runs/${runId}`);
        expect(response.status()).toBe(200);
        detail = (await response.json()) as RunDetail;
        expect(detail.run.id).toBe(runId);
        // Fail fast on terminal failure without printing inputs, outputs or error text.
        if (['failed', 'canceled'].includes(detail.run.status))
          throw new Error(`Access run ${runId} ended ${detail.run.status} during execution`);
        return detail.run.status;
      },
      {
        // Completion includes confirmation delivery and native provider actions;
        // the configured test deadline, not a five-second latency SLA, bounds it.
        timeout: test.info().timeout,
        message: 'The isolated worker must complete the admitted access run',
      },
    )
    .toBe('succeeded');
  if (!detail) throw new Error('Completed process has no run detail');
  return detail;
}

function executionOutput(detail: RunDetail, nodeId: string): Record<string, unknown> {
  const step = detail.steps.find((item) => item.node_id === nodeId && item.phase === 'execution');
  if (!step) throw new Error(`Execution step ${nodeId} is missing`);
  expect(step.status).toBe('succeeded');
  return step.outputs as Record<string, unknown>;
}

for (const term of ['term', 'indefinite'] as const) {
  // Validate canonical fixture structure during collection, even without a live stand.
  const body = grantProcess(`E2E managed access ${term}`, term === 'term');
  validateLaunchContract(
    body,
    [
      'directory_source',
      'login',
      'given_name',
      'surname',
      'mail_domain',
      'mail',
      'initial_password',
      'group_id',
      ...(term === 'term' ? ['expires_at'] : []),
    ],
    {
      create_account: 'directory.create_user',
      resolve_account: 'access.resolve_account',
      grant_access: 'access.grant',
    },
  );
  test(`managed access ${term}: ordinary process launch, custom expiry and read-only history`, async ({
    page,
  }, info) => {
    const { source, groupDn, password } = standInputs();
    const callback = await signInAtKeycloak(
      page,
      process.env.E2E_OIDC_USER ?? 'ada.engine',
      process.env.E2E_OIDC_PASSWORD ?? '',
    );
    expect(callback.status()).toBe(303);
    await page.waitForURL('**/');
    const directWrites: string[] = [];
    page.on('request', (request) => {
      if (
        request.method() !== 'GET' &&
        /\/api\/people\/[^/]+\/grants(?:\/|$)/.test(new URL(request.url()).pathname)
      )
        directWrites.push(new URL(request.url()).pathname);
    });
    const sourceResponse = await page.request.get(`/api/sources/${encodeURIComponent(source)}`);
    expect(sourceResponse.status()).toBe(200);
    const directory = (await sourceResponse.json()) as { id: string };
    let context: PersonSummary | undefined;
    await expect
      .poll(
        async () => {
          const peopleResponse = await page.request.get('/api/people', {
            params: { source_id: directory.id, limit: 1 },
          });
          expect(peopleResponse.status()).toBe(200);
          context = ((await peopleResponse.json()) as ApiPage<PersonSummary>).items[0];
          return context !== undefined;
        },
        { timeout: test.info().timeout, message: 'Seeded source sync must expose a launch person' },
      )
      .toBe(true);
    if (!context) throw new Error('Isolated directory has no launch-context person');
    const groupsResponse = await page.request.get(
      `/api/sources/${encodeURIComponent(source)}/groups`,
      { params: { q: groupDn } },
    );
    expect(groupsResponse.status()).toBe(200);
    const groups = (await groupsResponse.json()) as ApiPage<DirectoryGroup>;
    const matching = groups.items.filter(
      (candidate) => candidate.external_id.toLowerCase() === groupDn.toLowerCase(),
    );
    expect(matching).toHaveLength(1);
    const group = matching[0];
    if (!group) throw new Error('Isolated directory group is missing');
    expect(group.management_available).toBe(true);
    const login = `ea-${info.project.name[0]}${term[0]}-${randomUUID().slice(0, 10)}`;
    const name = `e2e-access-${info.project.name}-${term}-${login}`;
    await publish(page, name, body);
    await page.goto(`/people/${context.id}`);
    await expect(page.getByRole('heading', { name: context.display_name, level: 1 })).toBeVisible();
    const expiry = new Date(Date.now() + 31 * 86_400_000);
    expiry.setSeconds(0, 0);
    const expiresAt = accessExpiry(expiry);
    const mailDomain = 'urm.qa';
    const grantRequest = await launchProcess(
      page,
      name,
      {
        directory_source: source,
        login,
        given_name: 'E2E Access',
        surname: login,
        mail_domain: mailDomain,
        mail: `${login}@${mailDomain}`,
        initial_password: password,
        group_id: group.id,
        ...(term === 'term' ? { expires_at: expiry.toISOString() } : {}),
      },
      body,
      { group },
    );
    const admitted = await admittedRun(page, grantRequest);
    await page.goto(`/runs/${admitted}`);
    await page.getByRole('textbox', { name: 'Адрес почты', exact: true }).fill(`${login}@urm.qa`);
    await page.getByRole('button', { name: 'Отправить ответ', exact: true }).click();
    const run = await completedProcess(page, admitted);
    const created = executionOutput(run, 'create_account');
    expect(created.changed).toBe(1);
    const resolved = executionOutput(run, 'resolve_account');
    expect(resolved).toMatchObject({
      person_id: expect.any(String),
      account_id: expect.any(String),
    });
    const receipt = executionOutput(run, 'grant_access');
    expect(receipt).toMatchObject({ action: 'access.grant', command_state: 'complete' });
    const personResponse = await page.request.get(`/api/people/${String(resolved.person_id)}`);
    expect(personResponse.status()).toBe(200);
    const person = (await personResponse.json()) as PersonDetail;
    expect(person.display_name).toContain(login);
    expect(person.id).not.toBe(context.id);
    expect(person.accounts.find((account) => account.id === resolved.account_id)?.external_id).toBe(
      created.dn,
    );
    const inventoryResponse = await page.request.get(`/api/people/${person.id}/grants`);
    expect(inventoryResponse.status()).toBe(200);
    const inventory = (await inventoryResponse.json()) as ApiPage<AccessGrant>;
    const grant = inventory.items.find(
      (candidate) => candidate.group_id === group.id && !candidate.revoked_at,
    );
    if (!grant) throw new Error('Launched process produced no grant');
    expect(receipt.grant_ids).toEqual([grant.id]);
    expect(grant.state).toBe('active');
    expect(grant.apply_state).toBe('applied');
    expect(grant.ownership).toBe('urm');
    expect(grant.expires_at).toBe(term === 'term' ? expiresAt : null);
    await page.goto(`/people/${person.id}`);
    const row = page.locator(`[data-entity-id="${grant.id}"]`);
    await expect(row).toBeVisible();
    await expect(row.getByText('Членство обнаружено')).toHaveCount(0);
    await expect(row.getByRole('button', { name: /^Действия:/ })).toHaveCount(0);
    if (term === 'indefinite') await expect(row.getByText('бессрочно')).toBeVisible();
    await page.screenshot({ path: info.outputPath(`grant-process-${term}.png`), fullPage: true });
    const revokeName = `${name}-revoke`;
    await publish(page, revokeName, REVOKE);
    await page.goto(`/people/${person.id}`);
    const revokeRequest = await launchProcess(
      page,
      revokeName,
      { person_id: person.id, grant_id: grant.id },
      REVOKE,
      { person, grant },
    );
    const revokedRun = await completedProcess(page, await admittedRun(page, revokeRequest));
    expect(executionOutput(revokedRun, 'revoke_groups')).toMatchObject({
      action: 'access.revoke',
      command_state: 'complete',
      grant_ids: [grant.id],
      grants: [{ id: grant.id, state: 'revoked', membership_removed_at: expect.any(String) }],
    });
    await expect
      .poll(
        async () => {
          const response = await page.request.get(`/api/people/${person.id}/grants`);
          expect(response.status()).toBe(200);
          const grants = (await response.json()) as ApiPage<AccessGrant>;
          return grants.items.find((candidate) => candidate.id === grant.id)?.state;
        },
        { timeout: 5000 },
      )
      .toBe('revoked');
    await page.goto(`/people/${person.id}`);
    await expect(row).toHaveCount(0, { timeout: 5000 });
    await page.getByRole('combobox', { name: 'Режим списка' }).click();
    await page.getByRole('option', { name: 'История', exact: true }).click();
    await expect(row).toBeVisible();
    await expect(row.getByRole('button', { name: /^Действия:/ })).toHaveCount(0);
    expect(directWrites).toEqual([]);
  });
}
