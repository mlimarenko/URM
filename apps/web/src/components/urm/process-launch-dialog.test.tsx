import { createApiMock, createRouterMock } from '@/test/mocks';
import { useState } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useQueryClient } from '@tanstack/react-query';
import { ApiError, type RunForm } from '@/api';
import { renderWithProviders } from '@/test/render';
import { ProcessLaunchDialog } from './process-launch-dialog';
import type { LaunchContext } from './process-launch-dialog';
import { ProcessLaunchPicker } from './process-launch-picker';
import { SessionContext, type SessionValue } from '@/hooks/use-session';
import { MANAGED_GRANT, OBSERVED_ACCESS } from '@/test/access-fixtures';
import adoptTemplate from '../../../../../templates/access-adopt.json';
import revokeTemplate from '../../../../../templates/access-revoke.json';

const {
  getRunForm,
  getPerson,
  dryRunTemplate,
  runTemplate,
  createSchedule,
  preflightTemplate,
  navigate,
  listTemplates,
  listPeople,
  listGroupSources,
  listSourceGroups,
  listAccess,
  checkAccessEligibility,
} = vi.hoisted(() => ({
  getRunForm: vi.fn(),
  getPerson: vi.fn(),
  dryRunTemplate: vi.fn(),
  runTemplate: vi.fn(),
  createSchedule: vi.fn(),
  preflightTemplate: vi.fn(),
  navigate: vi.fn(),
  listTemplates: vi.fn(),
  listPeople: vi.fn(),
  listGroupSources: vi.fn(),
  listSourceGroups: vi.fn(),
  listAccess: vi.fn(),
  checkAccessEligibility: vi.fn(),
}));
vi.mock('@/api', (original) =>
  createApiMock(original, {
    getRunForm,
    getPerson,
    dryRunTemplate,
    runTemplate,
    createSchedule,
    preflightTemplate,
    listTemplates,
    listPeople,
    listGroupSources,
    listSourceGroups,
    listAccess,
    checkAccessEligibility,
  }),
);
vi.mock('@tanstack/react-router', () => ({
  ...createRouterMock({ pathname: '/processes/demo' }),
  useNavigate: () => navigate,
}));

const schema = {
  type: 'object',
  title: 'Launch',
  properties: {
    enabled: { type: 'boolean', title: 'Enabled', default: false },
    count: { type: 'number', title: 'Count', default: 0 },
    token: { type: 'string', title: 'Token', format: 'password', writeOnly: true },
    email: { type: 'string', title: 'Email', format: 'email' },
  },
  required: ['enabled', 'count'],
  additionalProperties: false,
};

function Harness({
  schedule = false,
  context,
}: Readonly<{ schedule?: boolean; context?: LaunchContext }>) {
  const [open, setOpen] = useState(true);
  return (
    <>
      <button
        onClick={() => {
          setOpen(true);
        }}
      >
        Open
      </button>
      <button
        onClick={() => {
          setOpen(false);
        }}
      >
        Force close
      </button>
      <ProcessLaunchDialog
        name="demo"
        intent={schedule ? { kind: 'schedule', everySeconds: 3600 } : { kind: 'run' }}
        open={open}
        context={context}
        onOpenChange={setOpen}
      />
    </>
  );
}

const launchConfirmation = 'Запустить процесс на источниках?';

type LaunchBindings = NonNullable<RunForm['resource_context']>['bindings'];

interface GroupFixture {
  id: string;
  source_id: string;
  source_name: string;
  external_id: string;
  display_name: string;
  members_count: number;
}

const canonicalBindings: LaunchBindings = {
  source_id: 'source',
  resource_type: 'resource',
  external_id: 'external',
};

const boundIdentityProperties = {
  source: { type: 'string' },
  resource: { type: 'string' },
  external: { type: 'string' },
};

/** A resource launch form that declares the three bound identity fields. */
const boundIdentitySchema: RunForm['schema'] = {
  type: 'object',
  properties: boundIdentityProperties,
  required: ['source', 'resource', 'external'],
};

/** The bound identity form plus a hidden secret field. */
const boundIdentitySecretSchema: RunForm['schema'] = {
  type: 'object',
  properties: {
    ...boundIdentityProperties,
    token: { type: 'string', format: 'password', writeOnly: true, title: 'Token' },
  },
  required: ['source', 'resource', 'external'],
};

type BoundLaunchContext = Extract<LaunchContext, { kind: 'resource' }>;

const boundLaunchContext = (overrides: Partial<BoundLaunchContext> = {}): BoundLaunchContext => ({
  kind: 'resource',
  ref: { source_id: 'uuid', resource_type: 'user', external_id: 'one' },
  observation_id: 'read',
  label: 'one',
  ...overrides,
});

function boundContext(bindings: LaunchBindings): NonNullable<RunForm['resource_context']> {
  return {
    accepts: [{ provider_kind: 'directory.ldap', resource_type: 'user' }],
    bindings,
    plan_nodes: [],
  };
}

function launchForm(
  formSchema: RunForm['schema'],
  options: { revision?: number; bindings?: LaunchBindings } = {},
): RunForm {
  return {
    state: 'ready',
    revision: options.revision ?? 7,
    schema: formSchema,
    ...(options.bindings ? { resource_context: boundContext(options.bindings) } : {}),
  };
}

function mockLaunchForm(
  formSchema: RunForm['schema'],
  options?: Parameters<typeof launchForm>[1],
): RunForm {
  const form = launchForm(formSchema, options);
  getRunForm.mockResolvedValue(form);
  return form;
}

function renderHarness(props: { schedule?: boolean; context?: LaunchContext } = {}) {
  return renderWithProviders(<Harness {...props} />);
}

async function openLaunchConfirmation() {
  await userEvent.click(screen.getByRole('button', { name: 'Запустить' }));
  return screen.findByRole('dialog', { name: launchConfirmation });
}

async function approveLaunch(confirmation: HTMLElement) {
  await userEvent.type(within(confirmation).getByRole('textbox'), 'запустить');
  await userEvent.click(within(confirmation).getByRole('button', { name: 'Подтвердить запуск' }));
}

async function confirmRun(confirmation: HTMLElement) {
  await approveLaunch(confirmation);
  await waitFor(() => {
    expect(runTemplate).toHaveBeenCalledWith('demo', { enabled: false, count: 0 }, 7);
  });
}

async function clickCheck() {
  await userEvent.click(screen.getByRole('button', { name: 'Проверить' }));
}

async function checkForm(expected: Record<string, unknown>) {
  await clickCheck();
  await waitFor(() => {
    expect(dryRunTemplate).toHaveBeenCalledWith('demo', expected, 7);
  });
}

async function requestPreflight(button = 'Запустить') {
  await userEvent.click(screen.getByRole('button', { name: button }));
  await waitFor(() => {
    expect(preflightTemplate).toHaveBeenCalledTimes(1);
  });
}

/** Holds the preflight response open; the returned call settles it inside act(). */
function deferPreflight() {
  let resolve!: (value: { valid: boolean; issues: [] }) => void;
  preflightTemplate.mockImplementation(
    () =>
      new Promise((done) => {
        resolve = done;
      }),
  );
  return async () => {
    await act(async () => {
      resolve({ valid: true, issues: [] });
      await Promise.resolve();
    });
  };
}

function expectNoLaunchDialog() {
  expect(screen.queryByRole('dialog', { name: launchConfirmation })).toBeNull();
}

function expectNothingSubmitted() {
  expect(dryRunTemplate).not.toHaveBeenCalled();
  expect(runTemplate).not.toHaveBeenCalled();
  expectNoLaunchDialog();
}

/** The dialog refuses to start a resource launch whose context the form does not declare. */
async function expectRejectedResourceContext() {
  expect(await screen.findByRole('alert')).toHaveTextContent('Контекст ресурса');
  expect(screen.getByRole('button', { name: 'Запустить' })).toBeDisabled();
  expect(preflightTemplate).not.toHaveBeenCalled();
}

/** Renders a registry-object context and waits until the matching field shows its id. */
async function expectPrefilledSubject(kind: 'account' | 'group') {
  renderHarness({ context: { kind, id: personUuid, label: 'Registry object' } });
  expect(await screen.findByLabelText('Subject')).toHaveValue('Registry object');
}

function mockGroupDirectory(groups: GroupFixture[]) {
  listTemplates.mockResolvedValue([{ name: 'demo', published: true }]);
  listGroupSources.mockResolvedValue([{ id: 'src', name: 'LDAP' }]);
  listSourceGroups.mockImplementation((_source: string, params: { q?: string }) => {
    const items = params.q ? groups.filter((entry) => entry.display_name === params.q) : groups;
    return Promise.resolve({ items, total: items.length, offset: 0, limit: 100 });
  });
}

async function openGroupSource() {
  await userEvent.click(screen.getByRole('combobox', { name: 'Источник групп' }));
  await userEvent.click(await screen.findByRole('option', { name: 'LDAP' }));
}

async function fillLdapGroup(name: string) {
  await openGroupSource();
  await screen.findByRole('button', { name: `Удалить ${name}`, hidden: true });
  await userEvent.click(screen.getByRole('button', { name: 'Готово' }));
}

async function pickGroups(names: string[]) {
  for (const name of names) {
    const opener = screen.getAllByRole('button', { name: /Выберите группу доступа…/ })[0];
    if (!opener) throw new Error('Missing group picker');
    await userEvent.click(opener);
    await fillLdapGroup(name);
  }
}

async function leaveAndReopenPicker(path: 'back' | 'close' | 'reset') {
  if (path === 'back')
    await userEvent.click(screen.getByRole('button', { name: 'К выбору процесса' }));
  else {
    await userEvent.keyboard('{Escape}');
    await userEvent.click(screen.getByRole('button', { name: 'Reopen picker' }));
  }
  await userEvent.click(await screen.findByRole('button', { name: 'demo' }));
}

beforeEach(() => {
  vi.clearAllMocks();
  listPeople.mockResolvedValue({ items: [], total: 0, offset: 0, limit: 100 });
  listGroupSources.mockResolvedValue([]);
  localStorage.setItem('urm.language', 'ru');
  mockLaunchForm(schema);
  preflightTemplate.mockResolvedValue({ valid: true, issues: [] });
  dryRunTemplate.mockResolvedValue({ run: { id: 'fixture-dry', status: 'succeeded' }, steps: [] });
  runTemplate.mockResolvedValue({
    id: 'fixture-request',
    status: 'pending',
    dry_run: false,
    template_name: 'demo',
    template_revision: 7,
    created_at: '2026-10-08T00:00:00Z',
    execution_manifest: { state: 'pinned', launch_form: schema, late_forms: {}, actions: [] },
  });
  createSchedule.mockResolvedValue({ id: 'fixture-schedule' });
  getPerson.mockImplementation((id: string) =>
    Promise.resolve({ accounts: [{ id: `account-${id}` }] }),
  );
});

it('preserves ordered resource bindings and dependent fields while editing and launching', async () => {
  const context = boundLaunchContext({
    ref: {
      source_id: '00000000-0000-4000-8000-000000000001',
      resource_type: 'user',
      external_id: 'external-1',
    },
    observation_id: 'observation-1',
    label: 'Resource',
  });
  mockLaunchForm(
    {
      type: 'object',
      title: 'Launch',
      additionalProperties: false,
      'x-urm-order': ['source', 'resource', 'external', 'note', 'summary'],
      properties: {
        source: { type: 'string', title: 'Source' },
        resource: { type: 'string', title: 'Type' },
        external: { type: 'string', title: 'External' },
        note: {
          type: 'string',
          title: 'Note',
          'x-urm-visible-if': { field: 'resource', operator: '==', literal: 'user' },
        },
        summary: { type: 'string', title: 'Summary', 'x-urm-compute': 'Object {{ external }}' },
      },
      required: ['source', 'resource', 'external', 'note'],
    },
    { bindings: canonicalBindings },
  );
  renderHarness({ context });
  const note = await screen.findByLabelText('Note');
  expect(screen.queryByLabelText('Source')).toBeNull();
  expect(screen.queryByLabelText('Type')).toBeNull();
  expect(screen.queryByLabelText('External')).toBeNull();
  await userEvent.type(note, 'manual');
  await waitFor(() => {
    expect(screen.getByLabelText('Summary')).toHaveValue('Object external-1');
  });
  await approveLaunch(await openLaunchConfirmation());
  await waitFor(() => {
    expect(runTemplate).toHaveBeenCalledWith(
      'demo',
      {
        source: context.ref.source_id,
        resource: 'user',
        external: 'external-1',
        note: 'manual',
        summary: 'Object external-1',
      },
      7,
      { ref: context.ref, observation_id: context.observation_id },
    );
  });
});

it('passes the immutable resource observation with declared bound identity and no person lookup', async () => {
  const context = boundLaunchContext({
    ref: {
      source_id: '00000000-0000-4000-8000-000000000001',
      resource_type: 'user',
      external_id: 'external-1',
    },
    observation_id: 'observation-1',
    label: 'user',
  });
  mockLaunchForm(boundIdentitySchema, { bindings: canonicalBindings });
  renderHarness({ context });
  await screen.findByText(/external-1/);
  await requestPreflight();
  await waitFor(() => {
    expect(preflightTemplate).toHaveBeenCalledWith(
      'demo',
      { source: context.ref.source_id, resource: 'user', external: 'external-1' },
      7,
      { ref: context.ref, observation_id: context.observation_id },
    );
  });
  expect(getPerson).not.toHaveBeenCalled();
  await approveLaunch(await screen.findByRole('dialog', { name: launchConfirmation }));
  await waitFor(() => {
    expect(runTemplate).toHaveBeenCalledWith(
      'demo',
      { source: context.ref.source_id, resource: 'user', external: 'external-1' },
      7,
      { ref: context.ref, observation_id: context.observation_id },
    );
  });
});

it('rejects an undeclared resource context without preflight', async () => {
  renderHarness({
    context: boundLaunchContext({
      ref: { source_id: 'id', resource_type: 'user', external_id: 'external' },
      label: 'resource',
    }),
  });
  await expectRejectedResourceContext();
});

it('drops secrets and delayed preflight when resource observation changes', async () => {
  const settlePreflight = deferPreflight();
  mockLaunchForm(boundIdentitySecretSchema, { bindings: canonicalBindings });
  function Switch() {
    const [observation, setObservation] = useState('first');
    return (
      <>
        <button
          onClick={() => {
            setObservation('second');
          }}
        >
          Switch observation
        </button>
        <Harness
          context={{
            kind: 'resource',
            ref: { source_id: 'uuid', resource_type: 'user', external_id: 'one' },
            observation_id: observation,
            label: 'one',
          }}
        />
      </>
    );
  }
  renderWithProviders(<Switch />);
  await userEvent.type(await screen.findByLabelText('Token'), 'private-value');
  await requestPreflight();
  fireEvent.click(screen.getByRole('button', { name: 'Switch observation', hidden: true }));
  await settlePreflight();
  await waitFor(() => {
    expect(screen.getByLabelText('Token')).toHaveValue('');
  });
  expectNoLaunchDialog();
  expect(runTemplate).not.toHaveBeenCalled();
});

it('blocks duplicated identity bindings instead of submitting an overwritten identity', async () => {
  mockLaunchForm(
    {
      type: 'object',
      properties: { source: { type: 'string' }, external: { type: 'string' } },
    },
    { bindings: { ...canonicalBindings, resource_type: 'source' } },
  );
  renderHarness({ context: boundLaunchContext() });
  await expectRejectedResourceContext();
});

it('invalidates pending resource preflight and secret values when the published revision changes', async () => {
  const settlePreflight = deferPreflight();
  const resourceForm = launchForm(boundIdentitySecretSchema, { bindings: canonicalBindings });
  getRunForm.mockResolvedValue(resourceForm);
  function Revision() {
    const client = useQueryClient();
    return (
      <>
        <button
          onClick={() => {
            getRunForm.mockResolvedValue({ ...resourceForm, revision: 8 });
            void client.invalidateQueries({ queryKey: ['templates', 'demo', 'run-form'] });
          }}
        >
          Update revision
        </button>
        <ProcessLaunchDialog
          open
          name="demo"
          intent={{ kind: 'run' }}
          context={{
            kind: 'resource',
            ref: { source_id: 'uuid', resource_type: 'user', external_id: 'one' },
            observation_id: 'read',
            label: 'one',
          }}
          onOpenChange={vi.fn()}
        />
      </>
    );
  }
  renderWithProviders(<Revision />);
  await userEvent.type(await screen.findByLabelText('Token'), 'private-value');
  await requestPreflight();
  fireEvent.click(screen.getByRole('button', { name: 'Update revision', hidden: true }));
  expect(await screen.findByText(/Опубликована новая версия формы/)).toBeVisible();
  await settlePreflight();
  expectNoLaunchDialog();
  expect(runTemplate).not.toHaveBeenCalled();
  await userEvent.click(
    screen.getByRole('button', { name: 'Сбросить черновик и загрузить новую версию' }),
  );
  expect(await screen.findByLabelText('Token')).toHaveValue('');
});

it.each(['Проверить', 'Запустить'] as const)(
  'does not continue %s after a delayed preflight resolves following external close',
  async (button) => {
    const settlePreflight = deferPreflight();
    renderHarness();
    await screen.findByLabelText('Enabled');
    await requestPreflight(button);
    fireEvent.click(screen.getByText('Force close'));
    await settlePreflight();
    expectNothingSubmitted();
  },
);

it.each(['Проверить', 'Запустить'] as const)(
  'invalidates pending %s on person or revision change',
  async (button) => {
    for (const change of ['person', 'revision'] as const) {
      const settlePreflight = deferPreflight();
      function Switcher() {
        const [id, setId] = useState('person-1');
        const client = useQueryClient();
        return (
          <>
            <button
              onClick={() => {
                setId('person-2');
              }}
            >
              Switch person
            </button>
            <button
              onClick={() => {
                getRunForm.mockResolvedValue({ state: 'ready', revision: 8, schema });
                void client.invalidateQueries({ queryKey: ['templates', 'demo', 'run-form'] });
              }}
            >
              Update revision
            </button>
            <ProcessLaunchDialog
              name="demo"
              intent={{ kind: 'run' }}
              open
              context={{ kind: 'person', id, label: id }}
              onOpenChange={vi.fn()}
            />
          </>
        );
      }
      const view = renderWithProviders(<Switcher />);
      await screen.findByLabelText('Enabled');
      await requestPreflight(button);
      expect(screen.getByRole('button', { name: button })).toBeDisabled();
      fireEvent.click(screen.getByRole('button', { name: button }));
      expect(preflightTemplate).toHaveBeenCalledTimes(1);
      if (change === 'person') {
        fireEvent.click(screen.getByText('Switch person'));
        await screen.findByText('person-2');
      } else {
        fireEvent.click(screen.getByText('Update revision'));
        await waitFor(() => {
          expect(getRunForm).toHaveBeenCalledTimes(2);
        });
        await waitFor(() => {
          expect(screen.getByRole('button', { name: button })).toBeEnabled();
        });
      }
      await settlePreflight();
      expectNothingSubmitted();
      view.unmount();
      vi.clearAllMocks();
      mockLaunchForm(schema);
    }
  },
);

it('returns to the catalog and retains process A draft after visiting B', async () => {
  listTemplates.mockResolvedValue([
    { name: 'A', published: true },
    { name: 'B', published: true },
  ]);
  function PickerHarness() {
    const [open, setOpen] = useState(true);
    return (
      <>
        <button
          onClick={() => {
            setOpen(true);
          }}
        >
          Open picker
        </button>
        <ProcessLaunchPicker open={open} onOpenChange={setOpen} />
      </>
    );
  }
  renderWithProviders(<PickerHarness />);
  await userEvent.click(await screen.findByRole('button', { name: 'A' }));
  await userEvent.type(await screen.findByLabelText('Email'), 'person@example.test');
  await userEvent.click(screen.getByRole('button', { name: 'К выбору процесса' }));
  await userEvent.click(await screen.findByRole('button', { name: 'B' }));
  expect(await screen.findByLabelText('Email')).toHaveValue('');
  await userEvent.keyboard('{Escape}');
  await userEvent.click(screen.getByRole('button', { name: 'Open picker' }));
  await userEvent.click(await screen.findByRole('button', { name: 'A' }));
  expect(await screen.findByLabelText('Email')).toHaveValue('person@example.test');
});

const personUuid = '11111111-1111-4111-8111-111111111111';

it('requires explicit consent again after unchecking access adoption', async () => {
  mockLaunchForm(adoptTemplate.launch_form.schema);
  listTemplates.mockResolvedValue([
    { name: 'access-adopt', revision: 7, is_system: true, published: true },
  ]);
  renderWithProviders(
    <ProcessLaunchDialog
      open
      name="access-adopt"
      intent={{ kind: 'run' }}
      onOpenChange={vi.fn()}
    />,
  );
  const consent = await screen.findByRole('checkbox', { name: 'Разрешаю URM отозвать доступ' });
  expect(consent).toHaveAccessibleDescription(/По запросу/);
  expect(consent).not.toBeChecked();
  await userEvent.click(consent);
  expect(consent).toBeChecked();
  await userEvent.click(consent);
  await userEvent.click(screen.getByRole('button', { name: 'Запустить' }));
  expect(consent).toBeInvalid();
  expect(preflightTemplate).not.toHaveBeenCalled();
  expect(runTemplate).not.toHaveBeenCalled();
});

it('uses the inventory and shared confirmation for mixed stock revoke selections', async () => {
  const items = ['Managed', 'Observed'].map((group_name, index) => ({
    ...OBSERVED_ACCESS,
    id: `row-${String(index)}`,
    person_id: personUuid,
    group_name,
    source_name: 'Directory',
    account_id: '550e8400-e29b-41d4-a716-446655440011',
    group_id: `550e8400-e29b-41d4-a716-44665544001${String(index)}`,
    grant: index === 0 ? MANAGED_GRANT : null,
  }));
  mockLaunchForm(revokeTemplate.launch_form.schema);
  listTemplates.mockResolvedValue([
    ...['access-revoke', 'access-remove-observed'].map((name) => ({
      name,
      revision: 7,
      is_system: true,
      published: true,
    })),
  ]);
  listAccess.mockResolvedValue({ items, total: 2, limit: 25, offset: 0, sources: [] });
  checkAccessEligibility.mockResolvedValue({ eligible: true, reason: null });
  renderWithProviders(
    <ProcessLaunchDialog
      open
      name="access-revoke"
      intent={{ kind: 'run' }}
      context={{ kind: 'person', id: personUuid, label: 'Alice' }}
      onOpenChange={vi.fn()}
    />,
  );
  await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать все на странице' }));
  expect(screen.getByText('Managed')).toBeVisible();
  expect(screen.getByText('Observed')).toBeVisible();
  expect(listAccess).toHaveBeenCalledWith(expect.objectContaining({ person_id: personUuid }));
  await userEvent.click(screen.getByRole('button', { name: 'Отозвать доступ' }));
  expect(runTemplate).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole('button', { name: 'Отозвать доступ (2)' }));
  await waitFor(() => {
    expect(runTemplate).toHaveBeenCalledTimes(2);
  });
  expect(runTemplate).toHaveBeenCalledWith(
    'access-revoke',
    { person_id: personUuid, grant_id: MANAGED_GRANT.id },
    7,
  );
  expect(runTemplate).toHaveBeenCalledWith(
    'access-remove-observed',
    {
      person_id: personUuid,
      account_id: items[1]?.account_id,
      group_id: items[1]?.group_id,
      accept_management: true,
    },
    7,
  );
});

it.each(['custom', 'revision', 'schema', 'schedule'] as const)(
  'keeps the published form for %s instead of the stock revoke selector',
  async (kind) => {
    mockLaunchForm(
      kind === 'schema'
        ? { ...revokeTemplate.launch_form.schema, title: 'Custom revoke' }
        : revokeTemplate.launch_form.schema,
    );
    listTemplates.mockResolvedValue([
      {
        name: 'access-revoke',
        revision: kind === 'revision' ? 8 : 7,
        is_system: kind !== 'custom',
        published: true,
      },
    ]);
    renderWithProviders(
      <ProcessLaunchDialog
        open
        name="access-revoke"
        intent={kind === 'schedule' ? { kind: 'schedule', everySeconds: 3600 } : { kind: 'run' }}
        context={{ kind: 'person', id: personUuid, label: 'Alice' }}
        onOpenChange={vi.fn()}
      />,
    );
    expect(await screen.findByRole('dialog', { name: /access-revoke/ })).toBeVisible();
    expect(listAccess).not.toHaveBeenCalled();
  },
);

it.each(['back', 'close'] as const)(
  'restores two independent automatic group fields after %s',
  async (path) => {
    const names = ['Alpha One', 'Alpha Two', 'Beta One', 'Beta Two'];
    const groups = names.map((name, index) => ({
      id: `${String(index + 1).repeat(8)}-1111-4111-8111-111111111111`,
      source_id: 'src',
      source_name: 'LDAP',
      display_name: name,
      external_id: `CN=${name},OU=IT`,
      members_count: 1,
    }));
    mockGroupDirectory(groups);
    mockLaunchForm({
      type: 'object',
      title: 'Launch',
      properties: {
        role: { type: 'string', title: 'Role', enum: ['A', 'B'], default: 'A' },
        first: {
          type: 'string',
          title: 'First',
          format: 'urm-group-id',
          'x-urm-role-groups': { A: 'Alpha One', B: 'Beta One' },
        },
        second: {
          type: 'string',
          title: 'Second',
          format: 'urm-group-id',
          'x-urm-role-groups': { A: 'Alpha Two', B: 'Beta Two' },
        },
        note: { type: 'string', title: 'Note' },
      },
      required: ['role'],
      additionalProperties: false,
    });
    function PickerHarness() {
      const [open, setOpen] = useState(true);
      return (
        <>
          <button
            onClick={() => {
              setOpen(true);
            }}
          >
            Reopen picker
          </button>
          <ProcessLaunchPicker open={open} onOpenChange={setOpen} />
        </>
      );
    }
    renderWithProviders(<PickerHarness />);
    await userEvent.click(await screen.findByRole('button', { name: 'demo' }));
    await userEvent.type(await screen.findByLabelText('Note'), 'keep');
    await pickGroups(['Alpha One', 'Alpha Two']);
    await leaveAndReopenPicker(path);
    await waitFor(() => {
      expect(screen.getAllByRole('button', { name: /Выберите группу доступа…/ })).toHaveLength(2);
    });
    expect(screen.getByLabelText('Note')).toHaveValue('keep');
    await userEvent.click(screen.getByRole('combobox', { name: 'Role' }));
    await userEvent.click(screen.getByRole('option', { name: 'B' }));
    await pickGroups(['Beta One', 'Beta Two']);
    await checkForm({
      role: 'B',
      first: groups[2]?.id,
      second: groups[3]?.id,
      note: 'keep',
    });
  },
);

it.each(['back', 'close'] as const)('restores group provenance after %s', async (path) => {
  await checkGroupDraft(path, 'automatic');
});

it.each(['back', 'close'] as const)('preserves manual group provenance after %s', async (path) => {
  await checkGroupDraft(path, 'manual');
});

it('preserves a manually cleared group after close', async () => {
  await checkGroupDraft('close', 'cleared');
});

it('drops prior manual provenance after an explicit revision reset', async () => {
  await checkGroupDraft('reset', 'cleared');
});

async function checkGroupDraft(
  path: 'back' | 'close' | 'reset',
  origin: 'automatic' | 'manual' | 'cleared',
) {
  const second = '22222222-2222-4222-8222-222222222222';
  const groups = [
    {
      id: personUuid,
      source_id: 'src',
      source_name: 'LDAP',
      display_name: 'Alpha',
      external_id: 'CN=Alpha,OU=IT',
      members_count: 1,
    },
    {
      id: second,
      source_id: 'src',
      source_name: 'LDAP',
      display_name: 'Beta',
      external_id: 'CN=Beta,OU=IT',
      members_count: 1,
    },
  ];
  mockGroupDirectory(groups);
  const launchFormFixture = launchForm({
    type: 'object',
    title: 'Launch',
    properties: {
      role: { type: 'string', title: 'Role', enum: ['A', 'B'], default: 'A' },
      subject: {
        type: 'string',
        title: 'Subject',
        format: 'urm-group-id',
        'x-urm-role-groups': { A: 'Alpha', B: 'Beta' },
      },
    },
    required: ['role'],
    additionalProperties: false,
  });
  getRunForm.mockResolvedValue(launchFormFixture);
  function PickerHarness() {
    const [open, setOpen] = useState(true);
    const client = useQueryClient();
    return (
      <>
        <button
          onClick={() => {
            setOpen(true);
          }}
        >
          Reopen picker
        </button>
        <button
          onClick={() => {
            getRunForm.mockResolvedValue({ ...launchFormFixture, revision: 8 });
            void client.invalidateQueries({ queryKey: ['templates', 'demo', 'run-form'] });
          }}
        >
          New revision
        </button>
        <ProcessLaunchPicker open={open} onOpenChange={setOpen} />
      </>
    );
  }
  renderWithProviders(<PickerHarness />);
  await userEvent.click(await screen.findByRole('button', { name: 'demo' }));
  await userEvent.click(await screen.findByRole('button', { name: /Выберите группу доступа…/ }));
  await fillLdapGroup('Alpha');
  await waitFor(() => {
    expect(screen.getByRole('button', { name: 'Удалить Alpha' })).toBeVisible();
  });
  if (origin !== 'automatic') {
    await userEvent.click(screen.getByRole('button', { name: 'Удалить Alpha' }));
    if (origin === 'manual') {
      await userEvent.click(screen.getByRole('button', { name: /Выберите группу доступа…/ }));
      await userEvent.click(await screen.findByRole('button', { name: /Alpha/ }));
      await userEvent.click(screen.getByRole('button', { name: 'Готово' }));
    }
    if (path === 'reset') {
      fireEvent.click(screen.getByText('New revision'));
      await userEvent.click(
        await screen.findByRole('button', { name: 'Сбросить черновик и загрузить новую версию' }),
      );
      await userEvent.click(
        await screen.findByRole('button', { name: /Выберите группу доступа…/ }),
      );
      await fillLdapGroup('Alpha');
      await userEvent.click(screen.getByRole('button', { name: 'Проверить' }));
      await waitFor(() => {
        expect(dryRunTemplate).toHaveBeenCalledWith('demo', { role: 'A', subject: personUuid }, 8);
      });
      return;
    }
  }
  await leaveAndReopenPicker(path);
  await userEvent.click(await screen.findByRole('combobox', { name: 'Role' }));
  await userEvent.click(screen.getByRole('option', { name: 'B' }));
  if (origin !== 'manual')
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: `Удалить ${personUuid}` })).toBeNull();
    });
  await userEvent.click(
    screen.getByRole('button', {
      name: origin === 'manual' ? /Изменить группу доступа/ : /Выберите группу доступа…/,
    }),
  );
  await openGroupSource();
  if (origin === 'automatic')
    await waitFor(() => {
      expect(listSourceGroups).toHaveBeenCalledWith('LDAP', { q: 'Beta', limit: 20 });
    });
  else expect(listSourceGroups).not.toHaveBeenCalledWith('LDAP', { q: 'Beta', limit: 20 });
  await userEvent.click(screen.getByRole('button', { name: 'Готово' }));
  await checkForm(
    origin === 'cleared'
      ? { role: 'B' }
      : { role: 'B', subject: origin === 'manual' ? personUuid : second },
  );
}

it.each([false, true])(
  'clears a default group list without restoring it (required=%s)',
  async (required) => {
    mockLaunchForm({
      type: 'object',
      title: 'Launch',
      properties: {
        group: {
          type: 'array',
          title: 'Groups',
          uniqueItems: true,
          default: [personUuid],
          items: { type: 'string', format: 'urm-group-id' },
        },
      },
      required: required ? ['group'] : [],
      additionalProperties: false,
    });
    renderHarness();
    expect(screen.queryByText(personUuid)).toBeNull();
    await userEvent.click(
      await screen.findByRole('button', { name: 'Удалить недоступную группу' }),
    );
    await checkForm({ group: [] });
  },
);

it.each(['account', 'group'] as const)(
  'prefills a matching %s list without splitting answers',
  async (kind) => {
    mockLaunchForm({
      type: 'object',
      title: 'Launch',
      properties: {
        subject: {
          type: 'array',
          title: 'Subject',
          uniqueItems: true,
          readOnly: true,
          items: { type: 'string', format: `urm-${kind}-id` },
        },
      },
      required: ['subject'],
      additionalProperties: false,
    });
    await expectPrefilledSubject(kind);
    await checkForm({ subject: [personUuid] });
  },
);

it.each(['account', 'group'] as const)('prefills a scalar %s context', async (kind) => {
  mockLaunchForm({
    type: 'object',
    title: 'Launch',
    properties: {
      subject: { type: 'string', title: 'Subject', format: `urm-${kind}-id`, readOnly: true },
    },
    required: ['subject'],
    additionalProperties: false,
  });
  await expectPrefilledSubject(kind);
  await checkForm({ subject: personUuid });
});

it('does not bind an account context to a group field', async () => {
  mockLaunchForm({
    type: 'object',
    title: 'Launch',
    properties: {
      group: { type: 'string', title: 'Group', format: 'urm-group-id', readOnly: true },
    },
    additionalProperties: false,
  });
  renderHarness({ context: { kind: 'account', id: personUuid, label: 'Account' } });
  expect(await screen.findByLabelText('Group')).toHaveValue('');
  expect(screen.getByText(/нет совместимого поля/)).toBeVisible();
  await checkForm({});
});

it('isolates drafts by context kind and id and retains them on refetch', async () => {
  const second = '22222222-2222-4222-8222-222222222222';
  mockLaunchForm({
    type: 'object',
    title: 'Launch',
    properties: {
      account: { type: 'string', title: 'Account', format: 'urm-account-id', readOnly: true },
      group: { type: 'string', title: 'Group', format: 'urm-group-id', readOnly: true },
      note: { type: 'string', title: 'Note' },
    },
    additionalProperties: false,
  });
  function Switcher() {
    const [context, setContext] = useState<{
      kind: 'account' | 'group';
      id: string;
      label: string;
    }>({ kind: 'account', id: personUuid, label: 'Account context' });
    const client = useQueryClient();
    return (
      <>
        <button
          onClick={() => {
            setContext({ kind: 'group', id: personUuid, label: 'Group context' });
          }}
        >
          Group context switch
        </button>
        <button
          onClick={() => {
            setContext({ kind: 'account', id: second, label: 'Other account' });
          }}
        >
          Other account switch
        </button>
        <button
          onClick={() => {
            setContext({ kind: 'account', id: personUuid, label: 'Account context' });
          }}
        >
          Original account
        </button>
        <button
          onClick={() => {
            void client.invalidateQueries({ queryKey: ['templates', 'demo', 'run-form'] });
          }}
        >
          Refresh context
        </button>
        <ProcessLaunchDialog
          name="demo"
          intent={{ kind: 'run' }}
          open
          context={context}
          onOpenChange={vi.fn()}
        />
      </>
    );
  }
  renderWithProviders(<Switcher />);
  await userEvent.type(await screen.findByLabelText('Note'), 'manual');
  fireEvent.click(screen.getByText('Refresh context'));
  await waitFor(() => {
    expect(getRunForm).toHaveBeenCalledTimes(2);
  });
  expect(screen.getByLabelText('Note')).toHaveValue('manual');
  fireEvent.click(screen.getByText('Group context switch'));
  await waitFor(() => {
    expect(screen.getByLabelText('Group')).toHaveValue('Group context');
  });
  expect(screen.getByLabelText('Note')).toHaveValue('');
  fireEvent.click(screen.getByText('Other account switch'));
  await waitFor(() => {
    expect(screen.getByLabelText('Account')).toHaveValue('Other account');
  });
  expect(screen.getByLabelText('Note')).toHaveValue('');
  fireEvent.click(screen.getByText('Original account'));
  await waitFor(() => {
    expect(screen.getByLabelText('Note')).toHaveValue('manual');
  });
});

it.each(['account', 'group'] as const)(
  'requires a target choice for multiple %s fields',
  async (kind) => {
    mockLaunchForm({
      type: 'object',
      title: 'Launch',
      properties: {
        first: { type: 'string', format: `urm-${kind}-id`, title: 'First', readOnly: true },
        second: { type: 'string', format: `urm-${kind}-id`, title: 'Second', readOnly: true },
        person: { type: 'string', format: 'urm-person-id', title: 'Person', readOnly: true },
      },
      additionalProperties: false,
    });
    renderHarness({ context: { kind, id: personUuid, label: 'Object' } });
    await screen.findByRole('button', { name: 'Second' });
    await clickCheck();
    expect(preflightTemplate).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: 'Second' }));
    expect(screen.getByLabelText('First')).toHaveValue('');
    expect(screen.getByLabelText('Second')).toHaveValue('Object');
    expect(screen.getByLabelText('Person')).toHaveValue('');
    await checkForm({ second: personUuid });
  },
);

it('launches typed group lists once without fanout', async () => {
  const second = '22222222-2222-4222-8222-222222222222';
  mockLaunchForm({
    type: 'object',
    title: 'Launch',
    properties: {
      group_id: {
        type: 'array',
        title: 'Group',
        uniqueItems: true,
        readOnly: true,
        default: [personUuid, second],
        items: { type: 'string', format: 'urm-group-id' },
      },
    },
    required: ['group_id'],
    additionalProperties: false,
  });
  renderHarness();
  await screen.findByLabelText('Group');
  await approveLaunch(await openLaunchConfirmation());
  await waitFor(() => {
    expect(runTemplate).toHaveBeenCalledExactlyOnceWith(
      'demo',
      { group_id: [personUuid, second] },
      7,
    );
  });
});

it('passes the person context to a single typed launch field', async () => {
  mockLaunchForm({
    type: 'object',
    properties: {
      subject: { type: 'string', format: 'urm-person-id', title: 'Subject', readOnly: true },
    },
    required: ['subject'],
    additionalProperties: false,
  });
  renderHarness({ context: { kind: 'person', id: personUuid, label: 'Alice' } });
  expect(await screen.findByLabelText('Subject')).toHaveValue('Alice');
  await checkForm({ subject: personUuid });
  await approveLaunch(await openLaunchConfirmation());
  await waitFor(() => {
    expect(runTemplate).toHaveBeenCalledWith('demo', { subject: personUuid }, 7);
  });
});

it('preserves a singleton typed person array in the launch request', async () => {
  mockLaunchForm({
    type: 'object',
    properties: {
      person_id: {
        type: 'array',
        uniqueItems: true,
        items: { type: 'string', format: 'urm-person-id' },
        title: 'Subject',
        readOnly: true,
      },
    },
    required: ['person_id'],
    additionalProperties: false,
  });
  renderHarness({ context: { kind: 'person', id: personUuid, label: 'Alice' } });
  expect(await screen.findByLabelText('Сотрудник')).toHaveValue('Alice');
  await checkForm({ person_id: [personUuid] });
});

it('asks which person field receives the context when several are declared', async () => {
  mockLaunchForm({
    type: 'object',
    properties: {
      requester: { type: 'string', format: 'urm-person-id', title: 'Requester', readOnly: true },
      subject: { type: 'string', format: 'urm-person-id', title: 'Subject', readOnly: true },
    },
    additionalProperties: false,
  });
  renderHarness({ context: { kind: 'person', id: personUuid, label: 'Alice' } });
  await screen.findByRole('button', { name: 'Subject' });
  await clickCheck();
  await userEvent.click(screen.getByRole('button', { name: 'Запустить' }));
  expect(preflightTemplate).not.toHaveBeenCalled();
  expect(dryRunTemplate).not.toHaveBeenCalled();
  expect(runTemplate).not.toHaveBeenCalled();
  await userEvent.click(await screen.findByRole('button', { name: 'Subject' }));
  expect(screen.getByLabelText('Subject')).toHaveValue('Alice');
  expect(screen.getByLabelText('Requester')).toHaveValue('');
  await checkForm({ subject: personUuid });
});

it('ignores array-level person format and never prefills it', async () => {
  mockLaunchForm({
    type: 'object',
    title: 'Launch',
    properties: {
      subject: {
        type: 'array',
        title: 'Subject',
        uniqueItems: true,
        format: 'urm-person-id',
        items: { type: 'string' },
      },
    },
    additionalProperties: false,
  });
  renderHarness({ context: { kind: 'person', id: personUuid, label: 'Alice' } });
  expect(await screen.findByText(/нет совместимого поля человека/)).toBeVisible();
  expect(screen.queryByRole('button', { name: /Выберите сотрудник(?:а|ов)/ })).toBeNull();
  await checkForm({});
});

it.each(['scalar', 'list'] as const)(
  'allows manual %s person selection without context',
  async (kind) => {
    mockLaunchForm({
      type: 'object',
      title: 'Launch',
      properties: {
        subject:
          kind === 'scalar'
            ? { type: 'string', format: 'urm-person-id', title: 'Subject' }
            : {
                type: 'array',
                uniqueItems: true,
                title: 'Subject',
                items: { type: 'string', format: 'urm-person-id' },
              },
      },
      required: ['subject'],
      additionalProperties: false,
    });
    listPeople.mockResolvedValue({
      items: [
        {
          id: personUuid,
          display_name: 'Alice Example',
          login: 'alice',
          primary_source_name: 'Directory',
        },
      ],
      total: 1,
      offset: 0,
      limit: 100,
    });
    renderHarness();
    await userEvent.click(
      await screen.findByRole('button', { name: /Выберите сотрудник(?:а|ов)/ }),
    );
    const picker = screen.getByRole('dialog', { name: 'Выбор сотрудников' });
    await userEvent.type(within(picker).getByPlaceholderText('Имя, логин или почта'), 'alice');
    await userEvent.click(await within(picker).findByRole('button', { name: /Alice Example/ }));
    await userEvent.click(within(picker).getByRole('button', { name: 'Готово' }));
    await checkForm({ subject: kind === 'scalar' ? personUuid : [personUuid] });
  },
);

it('rejects malformed person IDs before a launch request', async () => {
  mockLaunchForm({
    type: 'object',
    title: 'Launch',
    properties: {
      subject: {
        type: 'string',
        format: 'urm-person-id',
        title: 'Subject',
        readOnly: true,
        default: 'not-a-uuid',
      },
    },
    required: ['subject'],
    additionalProperties: false,
  });
  renderHarness();
  await screen.findByLabelText('Subject');
  expect(screen.getByRole('button', { name: 'Проверить' })).toBeDisabled();
  expect(preflightTemplate).not.toHaveBeenCalled();
});

it('retains non-secret draft on reopen but clears secret values', async () => {
  renderHarness();
  await userEvent.type(await screen.findByLabelText('Email'), 'person@example.test');
  await userEvent.type(screen.getByLabelText('Token'), 'secret');
  await userEvent.keyboard('{Escape}');
  await userEvent.click(screen.getByRole('button', { name: 'Open' }));
  expect(await screen.findByLabelText('Email')).toHaveValue('person@example.test');
  expect(screen.getByLabelText('Token')).toHaveValue('');
});

it('requires explicit reset when a newer form revision arrives with a draft', async () => {
  function RefetchHarness() {
    const queryClient = useQueryClient();
    return (
      <>
        <button
          onClick={() => {
            void queryClient.invalidateQueries({ queryKey: ['templates', 'demo', 'run-form'] });
          }}
        >
          Refresh form
        </button>
        <Harness />
      </>
    );
  }
  renderWithProviders(<RefetchHarness />);
  await userEvent.type(await screen.findByLabelText('Email'), 'person@example.test');
  getRunForm.mockResolvedValue({ state: 'ready', revision: 8, schema });
  fireEvent.click(screen.getByText('Refresh form'));
  expect(await screen.findByRole('alert')).toHaveTextContent('новая версия формы');
  expect(preflightTemplate).not.toHaveBeenCalled();
  await userEvent.click(
    screen.getByRole('button', { name: 'Сбросить черновик и загрузить новую версию' }),
  );
  expect(await screen.findByLabelText('Email')).toHaveValue('');
});

it('shows an unavailable person rather than launching with a missing context', async () => {
  getPerson.mockRejectedValue(new Error('not found'));
  renderHarness({ context: { kind: 'person', id: 'missing', label: 'Missing' } });
  expect(await screen.findByRole('alert')).toHaveTextContent('Выбранный человек недоступен');
  expect(dryRunTemplate).not.toHaveBeenCalled();
});

it('does not read or bind person context without people.read', async () => {
  const session: SessionValue = {
    me: null,
    query: {} as SessionValue['query'],
    can: (permission) => permission !== 'people.read',
  };
  renderWithProviders(
    <SessionContext.Provider value={session}>
      <Harness context={{ kind: 'person', id: 'person-1', label: 'Alice' }} />
    </SessionContext.Provider>,
    { withSession: false },
  );
  expect(await screen.findByRole('alert')).toHaveTextContent('Выбранный человек недоступен');
  expect(getPerson).not.toHaveBeenCalled();
});

it('keeps manual answers on rerender and resets them when the person changes', async () => {
  mockLaunchForm({
    type: 'object',
    properties: {
      subject: { type: 'string', format: 'urm-person-id', title: 'Subject', readOnly: true },
      note: { type: 'string', title: 'Note' },
    },
    required: ['subject'],
    additionalProperties: false,
  });
  function Switcher() {
    const [id, setId] = useState('person-1');
    const [, rerender] = useState(0);
    const queryClient = useQueryClient();
    return (
      <>
        <button
          onClick={() => {
            rerender((n) => n + 1);
          }}
        >
          Rerender
        </button>
        <button
          onClick={() => {
            void queryClient.invalidateQueries({ queryKey: ['templates', 'demo', 'run-form'] });
          }}
        >
          Refetch
        </button>
        <button
          onClick={() => {
            setId('person-2');
          }}
        >
          Switch
        </button>
        <Harness context={{ kind: 'person', id, label: id }} />
      </>
    );
  }
  renderWithProviders(<Switcher />);
  await userEvent.type(await screen.findByLabelText('Note'), 'manual');
  fireEvent.click(screen.getByText('Rerender'));
  expect(screen.getByLabelText('Note')).toHaveValue('manual');
  fireEvent.click(screen.getByText('Refetch'));
  await waitFor(() => {
    expect(getRunForm).toHaveBeenCalledTimes(2);
  });
  expect(screen.getByLabelText('Note')).toHaveValue('manual');
  fireEvent.click(screen.getByText('Switch'));
  await waitFor(() => {
    expect(screen.getByLabelText('Subject')).toHaveValue('person-2');
  });
  expect(screen.getByLabelText('Note')).toHaveValue('');
});

it('passes ordinary named string fields unchanged to server preflight', async () => {
  getPerson.mockResolvedValue({ accounts: [{ id: 'first' }, { id: 'second' }] });
  mockLaunchForm({
    type: 'object',
    properties: {
      person_id: { type: 'string', title: 'Person', readOnly: true, default: 'person-1' },
      account_id: {
        type: 'string',
        title: 'Account',
        readOnly: true,
        default: '__auto_primary__',
      },
    },
    required: ['person_id', 'account_id'],
    additionalProperties: false,
  });
  renderHarness();
  await screen.findByLabelText('Account');
  await userEvent.click(screen.getByRole('button', { name: 'Проверить' }));
  await waitFor(() => {
    expect(preflightTemplate).toHaveBeenCalledWith(
      'demo',
      { person_id: 'person-1', account_id: '__auto_primary__' },
      7,
    );
  });
  expect(getPerson).not.toHaveBeenCalled();
  await waitFor(() => {
    expect(dryRunTemplate).toHaveBeenCalledWith(
      'demo',
      { person_id: 'person-1', account_id: '__auto_primary__' },
      7,
    );
  });
});

describe('schema-declared launch accounts', () => {
  const accountUuid = 'aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa';
  const otherUuid = 'bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb';
  function accountForm(multiple: boolean, account?: string) {
    mockLaunchForm({
      type: 'object',
      title: 'Grant form',
      additionalProperties: false,
      required: ['person_id', 'grant_id'],
      properties: {
        person_id: multiple
          ? {
              type: 'array',
              items: { type: 'string', format: 'urm-person-id' },
              uniqueItems: true,
              title: 'Person',
              readOnly: true,
              default: [personUuid, otherUuid],
            }
          : {
              type: 'string',
              format: 'urm-person-id',
              title: 'Person',
              readOnly: true,
              default: personUuid,
            },
        grant_id: { type: 'string', title: 'Grant', readOnly: true, default: 'grant-1' },
        ...(account === undefined
          ? {}
          : {
              account_id: {
                type: 'string',
                format: 'urm-account-id',
                title: 'Account',
                readOnly: true,
                default: account,
              },
            }),
      },
    });
  }
  async function submit(intent: 'dry-run' | 'run' | 'batch') {
    renderHarness();
    await screen.findByLabelText('Grant');
    await userEvent.click(
      screen.getByRole('button', { name: intent === 'dry-run' ? 'Проверить' : 'Запустить' }),
    );
    if (intent !== 'dry-run') {
      await approveLaunch(screen.getByRole('dialog', { name: launchConfirmation }));
    }
    await waitFor(() => {
      expect(intent === 'dry-run' ? dryRunTemplate : runTemplate).toHaveBeenCalledTimes(1);
    });
  }
  it.each(['dry-run', 'run', 'batch'] as const)(
    'omits undeclared account resolution and insertion for %s',
    async (intent) => {
      accountForm(intent === 'batch');
      await submit(intent);
      // A scalar readonly person_id resolves its display label; no account is inferred.
      expect(getPerson).toHaveBeenCalledTimes(intent === 'batch' ? 0 : 1);
      const method = intent === 'dry-run' ? dryRunTemplate : runTemplate;
      expect(method).toHaveBeenNthCalledWith(
        1,
        'demo',
        {
          person_id: intent === 'batch' ? [personUuid, otherUuid] : personUuid,
          grant_id: 'grant-1',
        },
        7,
      );
    },
  );
  it.each(['dry-run', 'run'] as const)(
    'preserves an explicit declared account for %s',
    async (intent) => {
      getPerson.mockResolvedValue({ accounts: [{ id: accountUuid }] });
      accountForm(false, accountUuid);
      await submit(intent);
      expect(getPerson).toHaveBeenCalledTimes(1);
      expect(intent === 'dry-run' ? dryRunTemplate : runTemplate).toHaveBeenCalledWith(
        'demo',
        { person_id: personUuid, grant_id: 'grant-1', account_id: accountUuid },
        7,
      );
    },
  );
  it.each([false, true])(
    'sends typed requester and account to server preflight without inferring association (list=%s)',
    async (multiple) => {
      accountForm(multiple, accountUuid);
      renderHarness();
      await screen.findByLabelText('Grant');
      await clickCheck();
      await waitFor(() => {
        expect(preflightTemplate).toHaveBeenCalledWith(
          'demo',
          {
            person_id: multiple ? [personUuid, otherUuid] : personUuid,
            grant_id: 'grant-1',
            account_id: accountUuid,
          },
          7,
        );
      });
      expect(getPerson).toHaveBeenCalledTimes(multiple ? 0 : 1);
    },
  );
});

describe('process launch form', () => {
  it.each(['dry-run', 'run', 'schedule'] as const)(
    'normalizes hidden secrets for %s submission',
    async (intent) => {
      mockLaunchForm({
        ...schema,
        required: ['token'],
        properties: {
          enabled: schema.properties.enabled,
          token: {
            ...schema.properties.token,
            'x-urm-visible-if': { field: 'enabled', operator: '==', literal: true },
          },
        },
      });
      renderHarness({ schedule: intent === 'schedule' });
      await screen.findByLabelText('Enabled');
      expect(screen.queryByLabelText('Token')).toBeNull();
      await userEvent.click(screen.getByLabelText('Enabled'));
      await userEvent.type(screen.getByLabelText('Token'), 'discard');
      await userEvent.click(screen.getByLabelText('Enabled'));
      expect(screen.queryByLabelText('Token')).toBeNull();
      if (intent === 'dry-run') {
        await checkForm({ enabled: false });
      } else if (intent === 'run') {
        await userEvent.click(screen.getByRole('button', { name: 'Запустить' }));
        await approveLaunch(screen.getByRole('dialog', { name: launchConfirmation }));
        await waitFor(() => {
          expect(runTemplate).toHaveBeenCalledWith('demo', { enabled: false }, 7);
        });
      } else {
        await userEvent.click(screen.getByRole('button', { name: 'Добавить расписание' }));
        const dialog = screen.getByRole('dialog');
        await userEvent.type(within(dialog).getByRole('textbox'), 'запустить');
        await userEvent.click(within(dialog).getByRole('button', { name: 'Добавить расписание' }));
        await waitFor(() => {
          expect(createSchedule).toHaveBeenCalledWith(
            'demo',
            expect.objectContaining({ variables: { enabled: false }, expected_revision: 7 }),
          );
        });
      }
    },
  );
  it('offers retry for load errors other than an unavailable contract', async () => {
    getRunForm.mockRejectedValue(new ApiError(503, 'Temporary load failure'));
    renderHarness();
    expect(await screen.findByRole('button', { name: 'Повторить' })).toBeInTheDocument();
    expect(screen.queryByText(/Форма запуска недоступна/)).toBeNull();
    expect(screen.queryByRole('button', { name: 'Проверить' })).toBeNull();
  });

  it('does not expose runnable controls while the published schema is loading', () => {
    getRunForm.mockReturnValue(new Promise(() => undefined));
    renderHarness();
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Проверить' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Повторить' })).toBeNull();
  });

  it('uses schema controls and preserves typed false/zero with the loaded concurrency token', async () => {
    renderHarness();
    expect(await screen.findByLabelText('Enabled')).not.toBeChecked();
    expect(screen.getByText('Проверьте параметры перед запуском.')).toBeVisible();
    expect(screen.getByLabelText('Count')).toHaveValue(0);
    expect(screen.getByLabelText('Token')).toHaveAttribute('type', 'password');
    await checkForm({ enabled: false, count: 0 });
    expect(await screen.findByRole('link', { name: 'Открыть запуск' })).toBeInTheDocument();
  });

  it('submits the same typed list and ordered fields that the published form displays', async () => {
    mockLaunchForm({
      ...schema,
      properties: {
        ...schema.properties,
        role: {
          type: 'string',
          title: 'Роль',
          enum: ['staff', 'manager'],
          'x-urm-enum-labels': ['Сотрудник', 'Руководитель'],
          default: 'staff',
        },
        groups: {
          type: 'array',
          title: 'Группы',
          items: {
            type: 'string',
            enum: ['read', 'write'],
            'x-urm-enum-labels': ['Чтение', 'Запись'],
          },
          uniqueItems: true,
          default: ['read'],
          maxItems: 2,
        },
      },
      'x-urm-order': ['role', 'groups', 'enabled', 'count', 'token', 'email'],
    });
    renderHarness();
    await screen.findByRole('combobox', { name: 'Роль' });
    await userEvent.click(screen.getByRole('checkbox', { name: 'Запись' }));
    await checkForm({ enabled: false, count: 0, role: 'staff', groups: ['read', 'write'] });
  });

  it('opens the run list for an async request instead of inventing a nonexistent run ID', async () => {
    renderHarness();
    await screen.findByLabelText('Count');
    await userEvent.click(screen.getByRole('button', { name: 'Запустить' }));
    await confirmRun(screen.getByRole('dialog', { name: launchConfirmation }));
    await waitFor(() => {
      expect(navigate).toHaveBeenCalledWith({ to: '/runs' });
    });
  });

  it('blocks missing required answers and invalid email before network submission', async () => {
    renderHarness();
    await userEvent.clear(await screen.findByLabelText('Count'));
    expect(screen.getByLabelText('Count')).toHaveAttribute('aria-required', 'true');
    expect(screen.getByRole('button', { name: 'Проверить' })).toBeEnabled();
    await clickCheck();
    expect(screen.getByLabelText('Count')).toHaveFocus();
    expect(screen.getByLabelText('Count')).toHaveAttribute('aria-invalid', 'true');
    expect(dryRunTemplate).not.toHaveBeenCalled();
    await userEvent.type(screen.getByLabelText('Count'), '0');
    await userEvent.type(screen.getByLabelText('Email'), 'invalid');
    await clickCheck();
    expect(dryRunTemplate).not.toHaveBeenCalled();
  });

  it('focuses the visible trigger of a missing required enum answer', async () => {
    mockLaunchForm({
      type: 'object',
      title: 'Launch',
      properties: { role: { type: 'string', title: 'Role', enum: ['A', 'B'] } },
      required: ['role'],
      additionalProperties: false,
    });
    renderHarness();
    const trigger = await screen.findByRole('combobox', { name: 'Role' });
    await clickCheck();
    expect(trigger).toHaveFocus();
    expect(trigger).toHaveAttribute('aria-invalid', 'true');
    expect(dryRunTemplate).not.toHaveBeenCalled();
  });

  it('forgets secrets and reloads the published form after closing', async () => {
    renderHarness();
    await userEvent.type(await screen.findByLabelText('Token'), 'ephemeral-answer');
    await userEvent.keyboard('{Escape}');
    mockLaunchForm(schema, { revision: 8 });
    await userEvent.click(screen.getByRole('button', { name: 'Open' }));
    await userEvent.click(
      await screen.findByRole('button', { name: 'Сбросить черновик и загрузить новую версию' }),
    );
    expect(await screen.findByLabelText('Token')).toHaveValue('');
    await userEvent.click(screen.getByRole('button', { name: 'Проверить' }));
    await waitFor(() => {
      expect(dryRunTemplate).toHaveBeenCalledWith('demo', { enabled: false, count: 0 }, 8);
    });
  });

  it('has no inferred form or runnable buttons if the published contract is unavailable', async () => {
    getRunForm.mockRejectedValue(new ApiError(409, 'Form unavailable'));
    renderHarness();
    expect(await screen.findByText(/Форма запуска недоступна/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Проверить' })).toBeNull();
    expect(runTemplate).not.toHaveBeenCalled();
  });

  it('uses the same typed answers for a confirmed schedule', async () => {
    renderHarness({ schedule: true });
    await screen.findByLabelText('Count');
    await userEvent.click(screen.getByRole('button', { name: 'Добавить расписание' }));
    const confirmation = screen.getByRole('dialog', { name: 'Включить повторяющийся запуск?' });
    await userEvent.type(within(confirmation).getByRole('textbox'), 'запустить');
    await userEvent.click(
      within(confirmation).getByRole('button', { name: 'Добавить расписание' }),
    );
    await waitFor(() => {
      expect(createSchedule).toHaveBeenCalledWith('demo', {
        every_seconds: 3600,
        variables: { enabled: false, count: 0 },
        expected_revision: 7,
        enabled: true,
      });
    });
    expect(dryRunTemplate).not.toHaveBeenCalled();
  });

  it('requires confirmation for a real run and submits the loaded form concurrency token', async () => {
    renderHarness();
    await screen.findByLabelText('Count');
    await userEvent.click(screen.getByRole('button', { name: 'Запустить' }));
    expect(runTemplate).not.toHaveBeenCalled();
    const confirmation = screen.getByRole('dialog');
    await confirmRun(confirmation);
  });

  it('stops a conflicting launch before confirmation and names the field', async () => {
    preflightTemplate.mockResolvedValue({
      valid: false,
      issues: [{ field: 'email', code: 'account_mail', message: 'mail address is already taken' }],
    });
    renderHarness();
    await screen.findByLabelText('Count');
    await userEvent.click(screen.getByRole('button', { name: 'Запустить' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Email: адрес почты уже занят');
    expect(screen.getByLabelText('Email')).toHaveAttribute('aria-invalid', 'true');
    expect(screen.queryByRole('button', { name: 'Подтвердить запуск' })).not.toBeInTheDocument();
    expect(runTemplate).not.toHaveBeenCalled();
  });

  it('keeps answers visible and blocks submission when the loaded revision is stale', async () => {
    preflightTemplate.mockRejectedValue(new ApiError(409, 'Stale revision'));
    renderHarness();
    await userEvent.type(await screen.findByLabelText('Email'), 'person@example.org');
    await userEvent.click(screen.getByRole('button', { name: 'Запустить' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Процесс изменился');
    expect(screen.getByLabelText('Email')).toHaveValue('person@example.org');
    expect(preflightTemplate).toHaveBeenCalledWith(
      'demo',
      { enabled: false, count: 0, email: 'person@example.org' },
      7,
    );
    expect(screen.getByRole('button', { name: 'Запустить' })).toBeDisabled();
    expect(runTemplate).not.toHaveBeenCalled();
  });
});
