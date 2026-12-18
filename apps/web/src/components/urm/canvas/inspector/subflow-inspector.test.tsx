import { useState } from 'react';
import { fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, expect, it, vi } from 'vitest';
import type { ProcessBody, Violation } from '@/api';
import { renderWithProviders } from '@/test/render';
import { useChildCatalogData } from './child-catalog';
import { ChildCatalogProvider } from './child-catalog-provider';
import { SubflowInspector } from './subflow-inspector';
import { SaveGuardContext, type SaveGuardRegistration } from './save-guard';
import { editorReducer, initialEditorState } from '../model/editor-state';

const { getTemplate, listTemplates } = vi.hoisted(() => ({
  getTemplate: vi.fn(),
  listTemplates: vi.fn(),
}));
vi.mock('@/api', async (original) =>
  (await import('@/test/mocks')).createApiMock(original, { getTemplate, listTemplates }),
);

const inputs = {
  type: 'object',
  title: 'Inputs',
  additionalProperties: false,
  properties: { count: { type: 'integer', title: 'Count' } },
  required: ['count'],
};
const outputs = {
  type: 'object',
  title: 'Outputs',
  additionalProperties: false,
  properties: { id: { type: 'string' } },
  required: ['id'],
};
const body: ProcessBody = {
  schema_version: 1,
  start: 'child',
  nodes: [{ id: 'child', type: 'subflow', template: 'first', inputs: { count: 2 } }],
  edges: [],
};
const summary = (name: string, revision: number) => ({
  name,
  revision,
  published: true,
  display_title: name,
  category: 'custom',
  is_system: false,
  updated_at: '',
});
const pin = {
  state: 'pinned',
  subflows: {
    child: {
      template_name: 'first',
      template_revision: 3,
      inputs_schema: inputs,
      outputs_schema: outputs,
    },
  },
};

function Harness({
  published = false,
  manifest = null,
  fieldViolations = new Map(),
}: Readonly<{
  published?: boolean;
  manifest?: unknown;
  fieldViolations?: ReadonlyMap<string, readonly Violation[]>;
}>) {
  const [state, setState] = useState(() => initialEditorState(body));
  const current = state.doc.body;
  const catalog = useChildCatalogData(current, body, published, manifest, true);
  const node = current.nodes[0];
  if (!node) throw new Error('missing node');
  return (
    <ChildCatalogProvider value={catalog}>
      <SubflowInspector
        node={node}
        body={current}
        catalog={{ options: [], pending: false, error: false }}
        formFields={[
          { name: 'count', secret: false, schema: { type: 'integer' } },
          { name: 'label', secret: false, schema: { type: 'string' } },
        ]}
        lateFormSchemas={undefined}
        fieldViolations={fieldViolations}
        onUpdate={(patch) => {
          setState((previous) =>
            editorReducer(previous, { type: 'updateNode', id: node.id, patch }),
          );
        }}
      />
      <output data-testid="body">{JSON.stringify(node)}</output>
      <output data-testid="outputs">{JSON.stringify(catalog.outputSchemas.get('child'))}</output>
    </ChildCatalogProvider>
  );
}

beforeEach(() => {
  vi.clearAllMocks();
  listTemplates.mockResolvedValue([summary('first', 4), summary('second', 2)]);
  getTemplate.mockImplementation((name: string) =>
    Promise.resolve({
      name,
      published: true,
      revision: 4,
      body: { outputs_schema: outputs },
      execution_manifest: { state: 'pinned', launch_form: inputs },
    }),
  );
});

it('keeps the child input and vetoes save while its integer buffer is invalid', async () => {
  const guards = new Set<SaveGuardRegistration>();
  renderWithProviders(
    <SaveGuardContext.Provider
      value={(guard) => {
        guards.add(guard);
        return () => {
          guards.delete(guard);
        };
      }}
    >
      <Harness />
    </SaveGuardContext.Provider>,
  );
  const count = await screen.findByRole('spinbutton', { name: 'Count' });
  fireEvent.change(count, { target: { value: '2.5' } });
  expect(screen.getByTestId('body')).toHaveTextContent('"count":2');
  expect([...guards].some((guard) => guard.guard() === false)).toBe(true);
  fireEvent.change(count, { target: { value: '3' } });
  expect(screen.getByTestId('body')).toHaveTextContent('"count":3');
  expect(guards.size).toBe(0);
});

it('edits typed child inputs and requires confirmation before clearing bindings on selection', async () => {
  renderWithProviders(<Harness />);
  const count = await screen.findByRole('spinbutton', { name: 'Count' });
  await userEvent.clear(count);
  await userEvent.type(count, '8');
  expect(screen.getByTestId('body')).toHaveTextContent('"count":8');
  await userEvent.click(screen.getByRole('combobox', { name: 'Дочерний процесс' }));
  await userEvent.click(screen.getByRole('option', { name: 'second (second)' }));
  expect(screen.getByRole('dialog')).toHaveTextContent('все текущие входы будут удалены');
  await userEvent.click(screen.getByRole('button', { name: 'Отмена' }));
  expect(screen.getByTestId('body')).toHaveTextContent('"count":8');
  await userEvent.click(screen.getByRole('combobox', { name: 'Дочерний процесс' }));
  await userEvent.click(screen.getByRole('option', { name: 'second (second)' }));
  await userEvent.click(screen.getByRole('button', { name: 'Сменить и очистить входы' }));
  expect(screen.getByTestId('body')).toHaveTextContent('"template":"second"');
  expect(screen.getByTestId('body')).toHaveTextContent('"inputs":{}');
});

it('uses frozen parent pins without reading the current child and reports revision drift', async () => {
  renderWithProviders(<Harness published manifest={pin} />);
  expect(await screen.findByText('Закрепленная версия: 3')).toBeVisible();
  expect(await screen.findByText('Текущая опубликованная версия: 4')).toBeVisible();
  expect(screen.getByRole('spinbutton', { name: 'Count' })).toHaveValue(2);
  expect(screen.getByTestId('outputs')).toHaveTextContent('"id"');
  expect(getTemplate).not.toHaveBeenCalled();
});

it('retains the frozen interface when the child is no longer published', async () => {
  listTemplates.mockResolvedValue([summary('second', 2)]);
  renderWithProviders(<Harness published manifest={pin} />);
  expect(await screen.findByRole('spinbutton', { name: 'Count' })).toHaveValue(2);
  expect(await screen.findByText(/Сейчас дочерний процесс не опубликован/)).toBeVisible();
  expect(getTemplate).not.toHaveBeenCalled();
});

it('inserts only compatible references into a typed child input', async () => {
  renderWithProviders(<Harness />);
  await screen.findByRole('spinbutton', { name: 'Count' });
  await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
  await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
  expect(screen.queryByRole('button', { name: 'form.label' })).toBeNull();
  await userEvent.click(screen.getByRole('button', { name: 'form.count' }));
  expect(screen.getByTestId('body')).toHaveTextContent('{{ form.count }}');
});

it('shows a server input type violation beside its field', async () => {
  const violations = new Map([
    [
      'inputs/count',
      [{ code: 'input_type', path: '/nodes/0/inputs/count', message: 'untrusted detail' }],
    ],
  ]);
  renderWithProviders(<Harness fieldViolations={violations} />);
  const input = await screen.findByRole('spinbutton', { name: 'Count' });
  expect(input).toHaveAttribute('aria-invalid', 'true');
  expect(screen.getByRole('alert')).not.toHaveTextContent('untrusted detail');
});

it('does not replace a missing frozen pin with the current child', async () => {
  renderWithProviders(<Harness published manifest={{ state: 'pinned', subflows: {} }} />);
  await waitFor(() => {
    expect(screen.getByRole('alert')).toHaveTextContent('Интерфейс дочернего процесса недоступен');
  });
  expect(getTemplate).not.toHaveBeenCalled();
  expect(screen.queryByRole('spinbutton', { name: 'Count' })).toBeNull();
});

it('shows inputs that no longer exist and removes them only on request', async () => {
  const changedPin = {
    state: 'pinned',
    subflows: {
      child: { ...pin.subflows.child, inputs_schema: { ...inputs, properties: {}, required: [] } },
    },
  };
  renderWithProviders(<Harness published manifest={changedPin} />);
  expect(await screen.findByText('Входы отсутствуют в текущей схеме: count')).toBeVisible();
  expect(screen.getByTestId('body')).toHaveTextContent('"count":2');
  await userEvent.click(screen.getByRole('button', { name: 'Удалить неизвестные входы' }));
  expect(screen.getByTestId('body')).toHaveTextContent('"inputs":{}');
});

it('does not render secret input controls from an invalid pin', async () => {
  const secretPin = {
    state: 'pinned',
    subflows: {
      child: {
        ...pin.subflows.child,
        inputs_schema: {
          ...inputs,
          properties: { password: { type: 'string', writeOnly: true } },
          required: ['password'],
        },
      },
    },
  };
  renderWithProviders(<Harness published manifest={secretPin} />);
  expect(await screen.findByText(/Интерфейс дочернего процесса недоступен/)).toBeVisible();
  expect(screen.queryByRole('textbox', { name: 'password' })).toBeNull();
});

it('rejects an unpublished current child interface', async () => {
  getTemplate.mockResolvedValue({
    name: 'first',
    published: false,
    revision: 5,
    body: {},
    execution_manifest: { state: 'pinned', launch_form: inputs },
  });
  renderWithProviders(<Harness />);
  await waitFor(() => {
    expect(screen.getByRole('alert')).toHaveTextContent('Интерфейс дочернего процесса недоступен');
  });
  expect(screen.queryByRole('spinbutton', { name: 'Count' })).toBeNull();
});
