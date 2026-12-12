import { expect, test, type Page } from '@playwright/test';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import type { RunDetail, RunFormWait, DirectoryGroup, ProcessBody } from '../src/api/types';
import { signInAtKeycloak } from './oidc-fixtures/sign-in';
import { expectCredentialDelivery } from './mail-delivery-fixtures';
import { publishCurrentProcess } from './process-fixtures';

const phase = process.env.E2E_FORM_PHASE;
// The orchestrator owns one prepare/restart/resume sequence; retries must not
// create another run or silently replace the durable identity receipt.
test.describe.configure({ retries: 0 });
const runMarker = process.env.E2E_RUN_ID ?? 'local';
const directory = '../../.ci/e2e-temporal';

function mailboxCommitment(snapshot: string): string {
  return createHash('sha256').update(snapshot).digest('hex');
}

test('mailbox commitment compares every serialized field without exposing failure values', () => {
  const canary = 'synthetic-mailbox-privacy-canary';
  const snapshot = JSON.stringify({ name: 'fixture', credentials: [canary], hash: 'original' });
  const before = mailboxCommitment(snapshot);
  expect(mailboxCommitment(snapshot)).toBe(before);
  for (const field of ['name', 'credentials', 'hash']) {
    const changed: Record<string, unknown> = JSON.parse(snapshot) as Record<string, unknown>;
    changed[field] = `${canary}-${field}`;
    let diagnostic = '';
    try {
      expect(mailboxCommitment(JSON.stringify(changed))).toBe(before);
    } catch (error) {
      diagnostic = String(error);
    }
    expect(diagnostic).toContain('toBe');
    expect(diagnostic).not.toContain(canary);
    expect(diagnostic).not.toContain('original');
  }
});
interface Receipt {
  runId: string;
  workflowId: string;
  temporalRunId: string;
  firstWaitId: string;
  secondWaitId: string;
  firstSubmissionId: string;
  firstValues: RunFormWait['values'];
  secondSchema: unknown;
}

async function readRun(page: Page, id: string): Promise<RunDetail> {
  const response = await page.request.get(`/api/runs/${id}`);
  expect(response.ok()).toBe(true);
  return response.json();
}
async function readWait(page: Page, id: string, waitId: string): Promise<RunFormWait> {
  const response = await page.request.get(`/api/runs/${id}/forms/${waitId}`);
  expect(response.ok()).toBe(true);
  return response.json();
}
async function waitForNode(page: Page, id: string, node: string): Promise<string> {
  let waitId: string | null = null;
  await expect
    .poll(
      async () => {
        waitId =
          (await readRun(page, id)).steps.find((step) => step.node_id === node)?.form_wait_id ??
          null;
        return waitId;
      },
      { timeout: 60_000 },
    )
    .toBeTruthy();
  if (!waitId) throw new Error('Wait was not discovered');
  return waitId;
}

async function nativeMailSnapshot(page: Page): Promise<string> {
  const response = await page.request.post('http://stalwart:8080/jmap', {
    headers: {
      Authorization: `Basic ${Buffer.from(`admin:${process.env.HARNESS_STALWART_ADMIN_PASSWORD ?? ''}`).toString('base64')}`,
    },
    data: {
      using: ['urn:ietf:params:jmap:core', 'urn:stalwart:jmap'],
      methodCalls: [['x:Account/get', {}, 'account']],
    },
  });
  expect(response.ok()).toBe(true);
  const body = (await response.json()) as {
    methodResponses: [string, { list: unknown[] }, string][];
  };
  expect(body.methodResponses[0]?.[0]).toBe('x:Account/get');
  return JSON.stringify(body.methodResponses[0]?.[1].list);
}

async function launchPublished(
  page: Page,
  name: string,
  variables: Record<string, unknown>,
): Promise<string> {
  expect(
    (await page.request.post(`/api/templates/${name}/run`, { data: { variables } })).status(),
  ).toBe(202);
  let id = '';
  await expect
    .poll(
      async () => {
        const response = await page.request.get('/api/runs?limit=100');
        id =
          ((await response.json()).items as RunDetail['run'][]).find(
            (run) => run.template_name === name,
          )?.id ?? '';
        return id;
      },
      { timeout: 60_000 },
    )
    .toBeTruthy();
  return id;
}

if (phase === 'confirmation-contact') {
  test('contact mode uses an existing mailbox only as a contact and leaves native mail state unchanged', async ({
    page,
  }) => {
    test.setTimeout(240_000);
    await signInAtKeycloak(
      page,
      process.env.E2E_OIDC_USER ?? 'ada.engine',
      process.env.E2E_OIDC_PASSWORD ?? '',
    );
    const body = JSON.parse(readFileSync('../../templates/onboarding.json', 'utf8')) as ProcessBody;
    const address = process.env.E2E_MANAGER_EMAIL ?? '';
    const variables = {
      directory_source: process.env.E2E_DIRECTORY_SOURCE,
      login: process.env.E2E_SYNTHETIC_LOGIN,
      given_name: 'Contact',
      surname: runMarker,
      mail_domain: 'urm.qa',
      create_mailbox: false,
      initial_password: process.env.E2E_SYNTHETIC_PASSWORD,
      expires_at: new Date(Date.now() + 86400_000).toISOString(),
      mail_source: process.env.E2E_MAIL_SOURCE,
      notify_source: process.env.E2E_NOTIFY_SOURCE,
      manager_email: address,
    };
    // Establish the existing-mail fixture through the installed plugin, not a
    // replacement provider or an onboarding mutation hidden before confirmation.
    const seedName = `e2e-contact-mail-${runMarker}`;
    const seedBody = {
      ...body,
      start: 'seed_mail',
      nodes: [
        {
          id: 'seed_mail',
          type: 'action',
          action: 'mail.create_mailbox',
          inputs: {
            source: '{{ form.mail_source }}',
            address: '{{ form.manager_email }}',
            password: '{{ form.initial_password }}',
          },
        },
      ],
      edges: [],
    };
    expect(
      (
        await page.request.post('/api/templates', { data: { name: seedName, body: seedBody } })
      ).status(),
    ).toBe(201);
    await publishCurrentProcess(page, seedName);
    let group: DirectoryGroup | undefined;
    await expect
      .poll(
        async () => {
          const response = await page.request.get(
            `/api/sources/${process.env.E2E_DIRECTORY_SOURCE ?? ''}/groups?limit=100`,
          );
          expect(response.ok()).toBe(true);
          group = ((await response.json()).items as DirectoryGroup[]).find(
            (item) =>
              item.external_id.toLowerCase() ===
              (process.env.E2E_DEFAULT_GROUP ?? '').toLowerCase(),
          );
          return group?.id;
        },
        { timeout: 60_000 },
      )
      .toBeTruthy();
    const inputs = { ...variables, group_id: group?.id };
    const seedId = await launchPublished(page, seedName, inputs);
    await expect
      .poll(async () => (await readRun(page, seedId)).run.status, { timeout: 60_000 })
      .toBe('succeeded');
    const before = mailboxCommitment(await nativeMailSnapshot(page));
    const name = `e2e-contact-${runMarker}`;
    expect((await page.request.post('/api/templates', { data: { name, body } })).status()).toBe(
      201,
    );
    await publishCurrentProcess(page, name);
    const id = await launchPublished(page, name, inputs);
    const waitId = await waitForNode(page, id, 'confirm_identity');
    await page.goto(`/runs/${id}`);
    await page.getByRole('textbox', { name: 'Адрес почты', exact: true }).fill(address);
    await page.getByRole('button', { name: 'Отправить ответ', exact: true }).click();
    await expect
      .poll(async () => (await readRun(page, id)).run.status, { timeout: 120_000 })
      .toBe('succeeded');
    const run = await readRun(page, id);
    expect(run.steps.map((step) => step.node_id)).toEqual([
      'confirm_identity',
      'create_account',
      'resolve_account',
      'grant_access',
      'send_credentials',
    ]);
    expect(run.steps.find((step) => step.node_id === 'confirm_identity')?.attempt).toBe(1);
    expect(run.steps.find((step) => step.node_id === 'create_account')?.inputs).toMatchObject({
      mail: address,
    });
    expect(run.steps.find((step) => step.node_id === 'send_credentials')?.inputs).toMatchObject({
      body: `Login: ${variables.login ?? ''}\nContact email: ${address}`,
    });
    // Compare privately: a failure must not print native credential/hash fields.
    const after = mailboxCommitment(await nativeMailSnapshot(page));
    expect(after).toBe(before);
    expect((await page.request.get(`/api/runs/${id}/forms/${waitId}`)).status()).toBe(409);
    await expectCredentialDelivery(page, address, variables.login ?? '', address);
    mkdirSync(directory, { recursive: true });
    writeFileSync(
      `${directory}/${name}.json`,
      JSON.stringify({
        runId: id,
        workflowId: run.run.temporal_workflow_id,
        temporalRunId: run.run.temporal_run_id,
        waitId,
      }),
      { mode: 0o600 },
    );
    await page.screenshot({ path: `${directory}/${name}-completed.png`, fullPage: true });
  });
}

if (!phase?.startsWith('confirmation-')) {
  test('sequential answers keep the same run, pinned B schema and A answer through API/worker restart', async ({
    page,
  }, info) => {
    test.setTimeout(180_000);
    await signInAtKeycloak(
      page,
      process.env.E2E_OIDC_USER ?? 'ada.engine',
      process.env.E2E_OIDC_PASSWORD ?? '',
    );
    const name = `e2e-forms-${runMarker}-${info.project.name}`;
    const canary = `form-canary-${name}`;
    const receiptPath = `${directory}/${name}.json`;
    const answerA = {
      type: 'object',
      title: 'A',
      additionalProperties: false,
      properties: {
        count: { type: 'integer', title: 'Count A', default: 7 },
        credential: { type: 'string', title: 'Credential A', writeOnly: true },
      },
      required: ['credential'],
    };
    const answerB = {
      type: 'object',
      title: 'B pinned',
      additionalProperties: false,
      properties: {
        enabled: { type: 'boolean', title: 'Enabled B', default: false },
        groups: {
          type: 'array',
          uniqueItems: true,
          title: 'Groups B',
          items: { type: 'string', enum: ['one', 'two'] },
          default: ['one'],
        },
      },
      required: ['enabled', 'groups'],
    };
    if (phase === 'prepare') {
      const created = await page.request.post('/api/forms', { data: { name, schema: answerB } });
      expect(created.ok()).toBe(true);
      const detail = await created.json();
      const draft = detail as { revision: number };
      expect(
        (
          await page.request.post(`/api/forms/${name}/publish`, {
            data: { expected_revision: draft.revision },
          })
        ).ok(),
      ).toBe(true);
      const body = {
        schema_version: 1,
        start: 'a',
        launch_form: {
          kind: 'inline',
          schema: {
            type: 'object',
            title: 'Start',
            properties: {},
            required: [],
            additionalProperties: false,
          },
        },
        nodes: [
          { id: 'a', name: 'Answer A', type: 'form', form: { kind: 'inline', schema: answerA } },
          { id: 'b', name: 'Answer B', type: 'form', form: { kind: 'catalog', name } },
          {
            id: 'consume',
            type: 'set',
            values: {
              count: '{{ steps.a.output.count }}',
              enabled: '{{ steps.b.output.enabled }}',
              groups: '{{ steps.b.output.groups }}',
            },
          },
          {
            id: 'secret-consumer',
            type: 'action',
            action: 'e2e.wait_for_flag',
            inputs: {
              flag: '/tmp/e2e-hold.flag',
              password: '{{ steps.a.output.credential }}',
              timeout_seconds: '{{ steps.a.output.count }}',
            },
          },
          {
            id: 'effect',
            type: 'action',
            action: 'notify.send_message',
            inputs: {
              source: process.env.E2E_NOTIFY_SOURCE ?? 'e2e-temporal-mailpit',
              to: `${name}@urm.qa`,
              subject: name,
              body: 'Sequential answers completed.',
            },
          },
        ],
        edges: [
          { from: 'a', to: 'b' },
          { from: 'b', to: 'consume' },
          { from: 'consume', to: 'secret-consumer' },
          { from: 'secret-consumer', to: 'effect' },
          { from: 'effect', to: null },
        ],
      };
      expect((await page.request.post('/api/templates', { data: { name, body } })).ok()).toBe(true);
      const revision = await publishCurrentProcess(page, name);
      expect(
        (
          await page.request.post(`/api/templates/${name}/run`, {
            data: { expected_revision: revision, variables: {} },
          })
        ).status(),
      ).toBe(202);
      let id = '';
      await expect
        .poll(
          async () => {
            const response = await page.request.get('/api/runs?limit=100');
            expect(response.ok()).toBe(true);
            const items = (await response.json()).items as RunDetail['run'][];
            id = items.find((run) => run.template_name === name)?.id ?? '';
            return id;
          },
          { timeout: 60_000 },
        )
        .toBeTruthy();
      const firstWaitId = await waitForNode(page, id, 'a');
      await page.goto(`/runs/${id}`);
      const credential = page.getByLabel('Credential A', { exact: false });
      await expect(credential).toHaveAttribute('type', 'password');
      await credential.fill(canary);
      await credential.press('Enter');
      const secondWaitId = await waitForNode(page, id, 'b');
      await page.reload();
      await expect(page.getByLabel('Enabled B', { exact: false })).toBeVisible();
      expect(
        await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth),
      ).toBe(true);
      const first = await readWait(page, id, firstWaitId);
      const second = await readWait(page, id, secondWaitId);
      expect(first.outcome).toBe('completed');
      if (typeof first.submission_id !== 'string')
        throw new Error('Completed A has no submission identity');
      expect(first.values).toEqual({ count: 7 });
      expect(second.schema).toEqual(answerB);
      const run = (await readRun(page, id)).run;
      const receipt: Receipt = {
        runId: id,
        workflowId: run.temporal_workflow_id,
        temporalRunId: run.temporal_run_id,
        firstWaitId,
        secondWaitId,
        firstSubmissionId: first.submission_id,
        firstValues: first.values,
        secondSchema: second.schema,
      };
      // Replacing the catalog form must not change the accepted request's schema.
      const currentForm = await page.request.get(`/api/forms/${name}`);
      expect(currentForm.ok()).toBe(true);
      const form = (await currentForm.json()) as { revision: number };
      const next = await page.request.put(`/api/forms/${name}`, {
        data: {
          expected_revision: form.revision,
          schema: { ...answerB, title: 'B replacement', properties: {}, required: [] },
        },
      });
      expect(next.ok()).toBe(true);
      const nextDraft = (await next.json()) as { revision: number };
      expect(
        (
          await page.request.post(`/api/forms/${name}/publish`, {
            data: { expected_revision: nextDraft.revision },
          })
        ).ok(),
      ).toBe(true);
      mkdirSync(directory, { recursive: true });
      writeFileSync(receiptPath, JSON.stringify(receipt));
      await page.screenshot({ path: `${directory}/${name}-pending.png`, fullPage: true });
      expect(JSON.stringify(await readRun(page, id))).not.toContain(canary);
      return;
    }
    expect(phase).toBe('resume');
    const receipt = JSON.parse(readFileSync(receiptPath, 'utf8')) as Receipt;
    const detail = await readRun(page, receipt.runId);
    expect(detail.run.temporal_workflow_id).toBe(receipt.workflowId);
    expect(detail.run.temporal_run_id).toBe(receipt.temporalRunId);
    expect(await waitForNode(page, receipt.runId, 'b')).toBe(receipt.secondWaitId);
    const first = await readWait(page, receipt.runId, receipt.firstWaitId);
    expect(first.values).toEqual(receipt.firstValues);
    expect(first.submission_id).toBe(receipt.firstSubmissionId);
    expect((await readWait(page, receipt.runId, receipt.secondWaitId)).schema).toEqual(
      receipt.secondSchema,
    );
    await page.goto(`/runs/${receipt.runId}`);
    await expect(page.getByLabel('Enabled B', { exact: false })).toBeVisible();
    await page.getByRole('button', { name: 'Отправить ответ', exact: true }).click();
    await expect
      .poll(async () => (await readRun(page, receipt.runId)).run.status, { timeout: 60_000 })
      .toBe('succeeded');
    const completed = await readRun(page, receipt.runId);
    expect(
      completed.steps.filter((step) => step.node_id === 'a' || step.node_id === 'b'),
    ).toHaveLength(2);
    expect(completed.steps.every((step) => step.attempt === 1)).toBe(true);
    expect(completed.steps.filter((step) => step.node_id === 'secret-consumer')).toHaveLength(1);
    expect(completed.steps.filter((step) => step.node_id === 'effect')).toHaveLength(1);
    expect(JSON.stringify(completed)).not.toContain(canary);
    await expect
      .poll(
        async () => {
          const response = await page.request.get('https://mailpit:8025/api/v1/messages?limit=100');
          expect(response.ok()).toBe(true);
          const messages = (await response.json()).messages as { Subject: string }[];
          return messages.filter((message) => message.Subject === name).length;
        },
        { timeout: 60_000 },
      )
      .toBe(1);
    const protectedFormRequests: string[] = [];
    page.on('request', (request) => {
      if (new URL(request.url()).pathname.startsWith(`/api/runs/${receipt.runId}/forms/`)) {
        protectedFormRequests.push(request.method());
      }
    });
    await page.reload();
    await expect(page.getByRole('heading', { name: 'Ответ: Answer B', exact: true })).toBeVisible();
    await expect(
      page.getByText('Ответ принят. Повторное заполнение недоступно.', { exact: true }),
    ).toHaveCount(2);
    await expect(page.getByRole('button', { name: 'Отправить ответ', exact: true })).toHaveCount(0);
    await expect(
      page.getByText('Состояние формы изменилось или ответ уже принят.', { exact: false }),
    ).toHaveCount(0);
    expect(protectedFormRequests).toEqual([]);
    await page.screenshot({ path: `${directory}/${name}-completed.png`, fullPage: true });
  });
}

if (phase?.startsWith('confirmation-') && phase !== 'confirmation-contact') {
  test('shipped onboarding corrects twice before mutation and retains the wait through restart', async ({
    page,
  }) => {
    test.setTimeout(240_000);
    await signInAtKeycloak(
      page,
      process.env.E2E_OIDC_USER ?? 'ada.engine',
      process.env.E2E_OIDC_PASSWORD ?? '',
    );
    const name = `e2e-confirm-${runMarker}`;
    const path = `${directory}/${name}.json`;
    const mail = process.env.E2E_SYNTHETIC_MAIL ?? '';
    if (phase === 'confirmation-prepare') {
      const body = JSON.parse(
        readFileSync('../../templates/onboarding.json', 'utf8'),
      ) as ProcessBody;
      const confirmation = body.nodes.find((node) => node.id === 'confirm_identity');
      if (!confirmation) throw new Error('Shipped confirmation node is missing');
      confirmation.timeout = 'PT5M';
      expect((await page.request.post('/api/templates', { data: { name, body } })).status()).toBe(
        201,
      );
      await publishCurrentProcess(page, name);
      let group: DirectoryGroup | undefined;
      await expect
        .poll(
          async () => {
            const groups = await page.request.get(
              `/api/sources/${process.env.E2E_DIRECTORY_SOURCE ?? ''}/groups?limit=100`,
            );
            expect(groups.ok()).toBe(true);
            group = ((await groups.json()).items as DirectoryGroup[]).find(
              (item) =>
                item.external_id.toLowerCase() ===
                (process.env.E2E_DEFAULT_GROUP ?? '').toLowerCase(),
            );
            return group?.id;
          },
          { timeout: 60_000 },
        )
        .toBeTruthy();
      expect(
        (
          await page.request.post(`/api/templates/${name}/run`, {
            data: {
              variables: {
                directory_source: process.env.E2E_DIRECTORY_SOURCE,
                login: process.env.E2E_SYNTHETIC_LOGIN,
                given_name: 'Email',
                surname: 'Confirmation',
                mail_domain: 'urm.qa',
                create_mailbox: true,
                initial_password: process.env.E2E_SYNTHETIC_PASSWORD,
                group_id: group?.id,
                expires_at: new Date(Date.now() + 86400_000).toISOString(),
                mail_source: process.env.E2E_MAIL_SOURCE,
                notify_source: process.env.E2E_NOTIFY_SOURCE,
                manager_email: process.env.E2E_MANAGER_EMAIL,
              },
            },
          })
        ).status(),
      ).toBe(202);
      let id = '';
      await expect
        .poll(
          async () => {
            const response = await page.request.get('/api/runs?limit=100');
            id =
              ((await response.json()).items as RunDetail['run'][]).find(
                (run) => run.template_name === name,
              )?.id ?? '';
            return id;
          },
          { timeout: 60_000 },
        )
        .toBeTruthy();
      let waitId = await waitForNode(page, id, 'confirm_identity');
      const original = await readWait(page, id, waitId);
      expect(original.deadline_at).not.toBeNull();
      expect(original.initial_values).toMatchObject({ mail: 'email.confirmation@urm.qa' });
      expect(
        (await readRun(page, id)).steps.filter((step) => step.node_id !== 'confirm_identity'),
      ).toHaveLength(0);
      await page.goto(`/runs/${id}`);
      const candidates = [
        ...(process.env.E2E_INVALID_LOGIN === '1'
          ? [{ login: 'bad login', reason: 'invalid' }]
          : []),
        ...['ada.engine', 'bram.compiler'].map((login) => ({ login, reason: 'occupied' })),
      ];
      for (const candidate of candidates) {
        await page.getByRole('textbox', { name: 'Логин', exact: true }).fill(candidate.login);
        await page.getByRole('textbox', { name: 'Адрес почты', exact: true }).fill(mail);
        await page.getByRole('button', { name: 'Отправить ответ', exact: true }).click();
        let next = '';
        await expect
          .poll(
            async () => {
              next =
                (await readRun(page, id)).steps.find((step) => step.node_id === 'confirm_identity')
                  ?.form_wait_id ?? '';
              return next !== waitId ? next : '';
            },
            { timeout: 60_000 },
          )
          .toBeTruthy();
        const successor = await readWait(page, id, next);
        expect(successor.attempt).toBe((await readWait(page, id, waitId)).attempt + 1);
        expect(successor.deadline_at).toBe(original.deadline_at);
        expect(successor.diagnostics).toContainEqual({
          check_id: 'directory_identity',
          field: 'login',
          reason_code: candidate.reason,
        });
        expect(
          (await readRun(page, id)).steps.filter((step) => step.node_id !== 'confirm_identity'),
        ).toHaveLength(0);
        waitId = next;
      }
      mkdirSync(directory, { recursive: true });
      const run = (await readRun(page, id)).run;
      writeFileSync(
        path,
        JSON.stringify({
          id,
          waitId,
          deadline: original.deadline_at,
          kind: 'confirmation',
          workflowId: run.temporal_workflow_id,
          temporalRunId: run.temporal_run_id,
        }),
        {
          mode: 0o600,
        },
      );
      await page.screenshot({ path: `${directory}/${name}-correction.png`, fullPage: true });
      return;
    }
    const receipt = JSON.parse(readFileSync(path, 'utf8')) as {
      id: string;
      waitId: string;
      deadline: string | null;
    };
    expect(await waitForNode(page, receipt.id, 'confirm_identity')).toBe(receipt.waitId);
    expect((await readWait(page, receipt.id, receipt.waitId)).deadline_at).toBe(receipt.deadline);
    await page.goto(`/runs/${receipt.id}`);
    await page
      .getByRole('textbox', { name: 'Логин', exact: true })
      .fill(process.env.E2E_SYNTHETIC_LOGIN ?? '');
    await page.getByRole('textbox', { name: 'Адрес почты', exact: true }).fill(mail);
    await page.getByRole('button', { name: 'Отправить ответ', exact: true }).click();
    await expect
      .poll(async () => (await readRun(page, receipt.id)).run.status, { timeout: 120_000 })
      .toBe('succeeded');
    const completed = await readRun(page, receipt.id);
    expect(completed.steps.map((step) => step.node_id)).toEqual([
      'confirm_identity',
      'create_account',
      'resolve_account',
      'grant_access',
      'create_mailbox',
      'send_credentials',
    ]);
    // Protected replay is intentionally closed after the run ends. The journal
    // supplies retained public outputs; the portal must not refetch the wait.
    expect(
      (await page.request.get(`/api/runs/${receipt.id}/forms/${receipt.waitId}`)).status(),
    ).toBe(409);
    expect(
      completed.steps.find((step) => step.node_id === 'confirm_identity')?.outputs,
    ).toMatchObject({ mail });
    expect(completed.steps.find((step) => step.node_id === 'create_account')?.inputs).toMatchObject(
      { mail },
    );
    expect(completed.steps.find((step) => step.node_id === 'create_mailbox')?.inputs).toMatchObject(
      { address: mail },
    );
    expect(
      completed.steps.find((step) => step.node_id === 'send_credentials')?.inputs,
    ).toMatchObject({
      body: `Login: ${process.env.E2E_SYNTHETIC_LOGIN ?? ''}\nContact email: ${mail}`,
    });
    await expectCredentialDelivery(
      page,
      process.env.E2E_MANAGER_EMAIL ?? '',
      process.env.E2E_SYNTHETIC_LOGIN ?? '',
      mail,
    );
    const nativeMail = await page.request.post('http://stalwart:8080/jmap', {
      headers: {
        Authorization: `Basic ${Buffer.from(`admin:${process.env.HARNESS_STALWART_ADMIN_PASSWORD ?? ''}`).toString('base64')}`,
      },
      data: {
        using: ['urn:ietf:params:jmap:core', 'urn:stalwart:jmap'],
        methodCalls: [
          ['x:Domain/get', {}, 'domain'],
          ['x:Account/get', {}, 'account'],
        ],
      },
    });
    expect(nativeMail.ok()).toBe(true);
    const native = (await nativeMail.json()) as {
      methodResponses: [
        string,
        { list: { id: string; name: string; domainId?: string }[] },
        string,
      ][];
    };
    const domain = native.methodResponses
      .find(([method]) => method === 'x:Domain/get')?.[1]
      .list.find((item) => item.name === 'urm.qa');
    expect(domain).toBeTruthy();
    const matches = native.methodResponses
      .find(([method]) => method === 'x:Account/get')?.[1]
      .list.filter((item) => item.name === mail.split('@')[0] && item.domainId === domain?.id);
    expect(matches).toHaveLength(1);
    const protectedReads: string[] = [];
    page.on('request', (request) => {
      if (new URL(request.url()).pathname.startsWith(`/api/runs/${receipt.id}/forms/`))
        protectedReads.push(request.method());
    });
    await page.reload();
    await expect(page.getByRole('button', { name: 'Отправить ответ', exact: true })).toHaveCount(0);
    await expect(
      page.getByText('Состояние формы изменилось или ответ уже принят.', { exact: false }),
    ).toHaveCount(0);
    expect(protectedReads).toEqual([]);
    await page.screenshot({ path: `${directory}/${name}-completed.png`, fullPage: true });
  });
}
