import { describe, expect, it, vi } from 'vitest';
import { useState } from 'react';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { I18nProvider } from '@/i18n/I18nProvider';
import type { ActionDefinition, ProcessBody, ProcessNode } from '@/api';
import { ActionInspector } from './action-inspector';
import type { ActionCatalog } from './types';
import { editorReducer, initialEditorState } from '../model/editor-state';

const schema = {
  type: 'object',
  required: ['host'],
  properties: {
    host: { type: 'string', title: 'host' },
    bind_password_ref: { type: 'string', format: 'urm-secret-ref' },
  },
};

/** `source` as the plugin declares it: the source configuration object. */
const sourceSchema = {
  type: 'object',
  required: ['source', 'login'],
  properties: {
    source: { $ref: '#/$defs/LdapConfig' },
    login: { type: 'string', title: 'login' },
  },
  $defs: {
    LdapConfig: {
      type: 'object',
      required: ['host'],
      properties: { host: { type: 'string' }, mode: { type: 'string' } },
    },
  },
};

function definition(name: string, pkg: string, inputs_schema: unknown = schema): ActionDefinition {
  return {
    name,
    package: pkg,
    ...mockPluginIdentity,
    form_check: false,
    provider_kinds: [],
    inputs_schema,
    outputs_schema: { type: 'object', properties: {} },
    undo: null,
  };
}

const body: ProcessBody = {
  schema_version: 1,
  start: 'a',
  nodes: [
    { id: 'a', type: 'action', action: 'directory.add' },
    { id: 'b', type: 'set', values: {} },
  ],
  edges: [],
};

function renderInspector(
  node: ProcessNode,
  catalog: ActionCatalog,
  onUpdate = vi.fn(),
  secretNames: string[] = [],
) {
  return render(
    <I18nProvider>
      <ActionInspector
        node={node}
        index={0}
        body={body}
        catalog={catalog}
        secretNames={secretNames}
        formFields={[]}
        fieldViolations={new Map()}
        onUpdate={onUpdate}
      />
    </I18nProvider>,
  );
}

/** Integrated render: the node's inputs really update, as the editor reducer does. */
function renderInspectorWithState(node: ProcessNode, catalog: ActionCatalog) {
  function Harness() {
    const [current, setCurrent] = useState(node);
    return (
      <I18nProvider>
        <ActionInspector
          node={current}
          index={0}
          body={body}
          catalog={catalog}
          secretNames={[]}
          formFields={[]}
          fieldViolations={new Map()}
          onUpdate={(patch) => {
            setCurrent(
              (previous) =>
                editorReducer(initialEditorState({ ...body, nodes: [previous] }), {
                  type: 'updateNode',
                  id: previous.id,
                  patch,
                }).doc.body.nodes[0] ?? previous,
            );
          }}
        />
        <output data-testid="inputs">{JSON.stringify(current.inputs ?? {})}</output>
      </I18nProvider>
    );
  }
  return render(<Harness />);
}

describe('action inspector', () => {
  it('shows the selected action with its parameters and hides the catalogue behind Change', () => {
    renderInspector(
      { id: 'a', type: 'action', action: 'directory.add', inputs: { host: 'ldap.local' } },
      { options: [definition('directory.add', 'directory')], pending: false, error: false },
    );

    expect(screen.getByText('directory.add')).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'host' })).toHaveValue('ldap.local');
    expect(screen.queryByRole('button', { name: 'directory.add' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Сменить действие' })).toBeInTheDocument();
  });

  it('opens the picker only after a deliberate Change action', async () => {
    renderInspector(
      { id: 'a', type: 'action', action: 'directory.add', inputs: {} },
      { options: [definition('directory.add', 'directory')], pending: false, error: false },
    );

    await userEvent.click(screen.getByRole('button', { name: 'Сменить действие' }));
    expect(screen.getByRole('button', { name: 'directory.add' })).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Поиск действия' })).toBeInTheDocument();
  });

  it('lets the SchemaForm drive action inputs', async () => {
    const onUpdate = vi.fn();
    renderInspector(
      { id: 'a', type: 'action', action: 'directory.add', inputs: {} },
      { options: [definition('directory.add', 'directory')], pending: false, error: false },
      onUpdate,
    );
    await userEvent.type(screen.getByRole('textbox', { name: 'host' }), 'x');
    expect(onUpdate).toHaveBeenLastCalledWith({ inputs: { host: 'x' } }, 'node:a:inputs.host');
  });

  it('renders a secret field as a reference control, never a value input', () => {
    renderInspector(
      { id: 'a', type: 'action', action: 'directory.add', inputs: {} },
      { options: [definition('directory.add', 'directory')], pending: false, error: false },
      vi.fn(),
      ['ldap-bind'],
    );
    expect(screen.getByRole('combobox', { name: 'bind_password_ref' })).toBeInTheDocument();
    expect(screen.queryByRole('textbox', { name: 'bind_password_ref' })).toBeNull();
  });

  it('keeps failure handling separated from the parameters', () => {
    renderInspector(
      { id: 'a', type: 'action', action: 'directory.add', inputs: {} },
      { options: [definition('directory.add', 'directory')], pending: false, error: false },
    );
    expect(screen.getByText('Поведение при ошибке')).toBeInTheDocument();
    expect(screen.getByText('Поведение при ошибке').closest('details')).not.toHaveAttribute('open');
    expect(screen.getByRole('combobox', { name: 'При ошибке' }).closest('details')).toBe(
      screen.getByText('Поведение при ошибке').closest('details'),
    );
  });

  it('announces a failed or pending catalog instead of offering actions', () => {
    const { unmount } = renderInspector(
      { id: 'a', type: 'action', inputs: {} },
      {
        options: undefined,
        pending: false,
        error: true,
      },
    );
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Каталог действий недоступен. Выбор действия выключен.',
    );
    unmount();
    renderInspector(
      { id: 'a', type: 'action', inputs: {} },
      {
        options: undefined,
        pending: true,
        error: false,
      },
    );
    expect(screen.getByRole('status')).toHaveTextContent('Читаем каталог действий…');
  });
});

describe('reserved source input', () => {
  it('authors source as a string/binding field, never an expanded configuration', () => {
    renderInspector(
      { id: 'a', type: 'action', action: 'directory.add', inputs: { source: 'ldap-branch' } },
      {
        options: [definition('directory.add', 'directory', sourceSchema)],
        pending: false,
        error: false,
      },
    );

    expect(screen.getByRole('textbox', { name: 'Источник' })).toHaveValue('ldap-branch');
    expect(screen.queryByRole('textbox', { name: 'source' })).toBeNull();
    // The configuration object's own fields must not be drawn in the node.
    expect(screen.queryByRole('textbox', { name: 'host' })).toBeNull();
    expect(screen.queryByRole('combobox', { name: 'mode' })).toBeNull();
  });

  it('offers the reference picker for a source binding', async () => {
    renderInspector(
      { id: 'a', type: 'action', action: 'directory.add', inputs: {} },
      {
        options: [definition('directory.add', 'directory', sourceSchema)],
        pending: false,
        error: false,
      },
    );
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    expect(screen.getByRole('group', { name: 'Запуск' })).toBeInTheDocument();
  });

  it('keeps a typed binding and writes it back as a string', async () => {
    renderInspectorWithState(
      { id: 'a', type: 'action', action: 'directory.add', inputs: {} },
      {
        options: [definition('directory.add', 'directory', sourceSchema)],
        pending: false,
        error: false,
      },
    );
    const field = screen.getByRole('textbox', { name: 'Источник' });
    await userEvent.type(field, 'ldap');
    expect(field).toHaveValue('ldap');
    expect(screen.getByTestId('inputs').textContent).toBe('{"source":"ldap"}');
  });

  it('never seeds a source configuration when an action is chosen', async () => {
    const onUpdate = vi.fn();
    renderInspector(
      { id: 'a', type: 'action', inputs: {} },
      {
        options: [definition('directory.add', 'directory', sourceSchema)],
        pending: false,
        error: false,
      },
      onUpdate,
    );
    await userEvent.click(screen.getByRole('button', { name: 'directory.add' }));
    expect(onUpdate).toHaveBeenCalledWith({ action: 'directory.add', inputs: {} }, 'node:a:action');
  });
});
import { mockPluginIdentity } from '@/mocks/db';
