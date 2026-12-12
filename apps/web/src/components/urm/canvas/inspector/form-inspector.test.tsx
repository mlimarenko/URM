import { describe, expect, it, vi } from 'vitest';
import { screen, within, fireEvent, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ProcessNode, ProcessBody } from '@/api';
import { renderWithProviders } from '@/test/render';
import { FormInspector } from './form-inspector';
import { NodeInspector } from './node-inspector';
import { actionCatalog } from '@/mocks/db';
import type { UpdateNode } from './types';
import { useState } from 'react';
import { editorReducer, initialEditorState } from '../model/editor-state';
import { mockPluginIdentity } from '@/mocks/db';

function CheckEditor() {
  const [state, setState] = useState(() =>
    initialEditorState({
      schema_version: 1,
      start: 'answer',
      edges: [],
      nodes: [
        {
          id: 'answer',
          type: 'form',
          form: { kind: 'inline', schema },
          checks: [
            { id: 'first', action: 'check', inputs: { count: 1 } },
            { id: 'second', action: 'check', inputs: { count: 7 } },
          ],
        },
      ],
    }),
  );
  const node = state.doc.body.nodes[0];
  if (!node) throw new Error('Missing form node');
  return (
    <>
      <FormInspector
        node={node}
        index={0}
        fieldViolations={new Map()}
        catalog={[
          {
            name: 'check',
            package: 'fixture',
            ...mockPluginIdentity,
            form_check: true,
            provider_kinds: [],
            undo: null,
            inputs_schema: schema,
            outputs_schema: {},
          },
        ]}
        onUpdate={(patch) => {
          setState(editorReducer(state, { type: 'updateNode', id: node.id, patch }));
        }}
      />
      <button
        onClick={() => {
          setState(editorReducer(state, { type: 'undo' }));
        }}
      >
        Undo check
      </button>
      <button
        onClick={() => {
          setState(editorReducer(state, { type: 'redo' }));
        }}
      >
        Redo check
      </button>
      <button
        onClick={() => {
          setState(initialEditorState(JSON.parse(JSON.stringify(state.doc.body)) as ProcessBody));
        }}
      >
        Reload check
      </button>
      <output data-testid="check-body">{JSON.stringify(state.doc.body)}</output>
    </>
  );
}

const schema = {
  type: 'object',
  title: 'Answer',
  properties: { count: { type: 'integer', title: 'Count', default: 0 } },
  required: [],
  additionalProperties: false,
};

function secondCheckInput() {
  const input = screen.getAllByRole('textbox', { name: 'ID проверки' })[1];
  if (!input) throw new Error('Missing second check');
  return input;
}

function checkRow(input: HTMLElement) {
  const row = input.parentElement;
  if (!row) throw new Error('Missing check row');
  return row;
}

describe('late form authoring', () => {
  it('retains the second check literal draft after deleting the first and traversing history', async () => {
    renderWithProviders(<CheckEditor />);
    const section = screen.getByRole('region', { name: 'Проверки ответа' });
    const row = checkRow(secondCheckInput());
    await userEvent.click(within(row).getByRole('button', { name: 'Ссылка / выражение' }));
    await userEvent.type(within(row).getByRole('textbox', { name: 'Count' }), '{{ answer.count }}');
    const remove = within(section).getAllByRole('button', { name: 'Удалить' })[0];
    if (!remove) throw new Error('Missing delete action');
    await userEvent.click(remove);
    await userEvent.click(screen.getByRole('button', { name: 'Undo check' }));
    await userEvent.click(screen.getByRole('button', { name: 'Redo check' }));
    await userEvent.click(within(section).getByRole('button', { name: 'Значение' }));
    expect(within(section).getByRole('spinbutton', { name: 'Count' })).toHaveValue(7);
    expect(JSON.parse(screen.getByTestId('check-body').textContent)).toMatchObject({
      nodes: [{ checks: [{ id: 'second', action: 'check', inputs: { count: 7 } }] }],
    });
  });
  it('keeps check ID typing focused without remounting binding drafts and resets them on reload', async () => {
    renderWithProviders(<CheckEditor />);
    const second = secondCheckInput();
    const row = checkRow(second);
    await userEvent.click(within(row).getByRole('button', { name: 'Ссылка / выражение' }));
    await userEvent.type(within(row).getByRole('textbox', { name: 'Count' }), '{{ answer.count }}');
    await userEvent.clear(second);
    await userEvent.type(second, 'renamed');
    expect(second).toHaveFocus();
    expect(second).toHaveValue('renamed');
    await userEvent.click(within(row).getByRole('button', { name: 'Значение' }));
    expect(within(row).getByRole('spinbutton', { name: 'Count' })).toHaveValue(7);
    await userEvent.click(within(row).getByRole('button', { name: 'Ссылка / выражение' }));
    await userEvent.click(screen.getByRole('button', { name: 'Reload check' }));
    const reloaded = checkRow(secondCheckInput());
    await userEvent.click(within(reloaded).getByRole('button', { name: 'Значение' }));
    expect(within(reloaded).getByRole('spinbutton', { name: 'Count' })).toHaveValue(null);
  });
  it('keeps proposal field titles visible when their values are references', () => {
    renderWithProviders(
      <FormInspector
        node={{
          id: 'answer',
          type: 'form',
          form: { kind: 'inline', schema },
          prefill: { count: '{{ form.count }}' },
        }}
        index={0}
        fieldViolations={new Map()}
        onUpdate={vi.fn()}
        catalog={actionCatalog}
      />,
    );
    expect(screen.getByText('Count', { exact: true })).toBeVisible();
  });
  it('adds only an explicitly eligible read-only check with a stable unused ID', async () => {
    const onUpdate = vi.fn<UpdateNode>();
    renderWithProviders(
      <FormInspector
        node={{ id: 'answer', type: 'form', form: { kind: 'inline', schema } }}
        index={0}
        fieldViolations={new Map()}
        onUpdate={onUpdate}
        catalog={actionCatalog}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Добавить проверку' }));
    const checks = onUpdate.mock.calls[0]?.[0].checks;
    expect(checks).toEqual([{ id: 'check_1', action: 'directory.check_user_create', inputs: {} }]);
  });
  it('returns keyboard focus to the trigger after Escape without changing the draft', async () => {
    const onUpdate = vi.fn();
    renderWithProviders(
      <FormInspector
        node={{ id: 'answer', type: 'form', form: { kind: 'inline', schema } }}
        index={0}
        fieldViolations={new Map()}
        onUpdate={onUpdate}
      />,
    );
    const trigger = screen.getByRole('button', { name: 'Настроить форму' });
    trigger.focus();
    await userEvent.keyboard('{Enter}');
    expect(await screen.findByRole('dialog', { name: 'Поздняя форма' })).toBeVisible();
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Поздняя форма' })).not.toBeInTheDocument();
      expect(trigger).toHaveFocus();
    });
    expect(onUpdate).not.toHaveBeenCalled();
  });
  it('requires explicit author confirmation for historical missing forms and Cancel writes nothing', async () => {
    const onUpdate = vi.fn();
    renderWithProviders(
      <FormInspector
        node={{ id: 'historic', type: 'form' }}
        index={0}
        fieldViolations={new Map()}
        onUpdate={onUpdate}
      />,
    );
    expect(screen.getByText('Форма не задана. Явно выберите схему для этого блока.')).toBeVisible();
    expect(onUpdate).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: 'Настроить форму' }));
    const editor = screen.getByRole('dialog', { name: 'Поздняя форма' });
    expect(within(editor).queryByRole('combobox', { name: 'Значения блоков' })).toBeNull();
    await userEvent.clear(within(editor).getByLabelText('Название', { exact: true }));
    await userEvent.type(
      within(editor).getByLabelText('Название', { exact: true }),
      'Discard this title',
    );
    await userEvent.click(within(editor).getByRole('button', { name: 'Отмена' }));
    expect(onUpdate).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: 'Настроить форму' }));
    expect(
      within(screen.getByRole('dialog', { name: 'Поздняя форма' })).getByLabelText('Название', {
        exact: true,
      }),
    ).toHaveValue('historic');
  });
  it('updates only the selected node with one tracked action, preserving sibling and launch definitions', async () => {
    const dispatch = vi.fn();
    const selected: ProcessNode = {
      id: 'selected',
      type: 'form',
      form: { kind: 'inline', schema },
    };
    const body: ProcessBody = {
      schema_version: 1,
      start: 'selected',
      launch_form: { kind: 'inline' as const, schema },
      nodes: [selected, { ...selected, id: 'sibling' }],
      edges: [],
    };
    renderWithProviders(
      <NodeInspector
        node={selected}
        index={0}
        body={body}
        catalog={{ options: [], pending: false, error: false }}
        secretNames={[]}
        formFields={[]}
        dispatch={dispatch}
        nodeViolations={[]}
        fieldViolations={new Map()}
        edgeViolations={new Map()}
      />,
    );
    expect(screen.getByText('steps.selected.output.count')).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Настроить форму' }));
    await userEvent.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    expect(dispatch).toHaveBeenCalledTimes(1);
    expect(dispatch).toHaveBeenCalledWith({
      type: 'updateNode',
      id: 'selected',
      patch: { form: { kind: 'inline', schema: { ...schema, 'x-urm-order': ['count'] } } },
    });
    expect(body.nodes[1]?.form).toEqual({ kind: 'inline', schema });
    expect(body.launch_form).toEqual({ kind: 'inline', schema });
  });
  it('shows server timeout diagnostics, sends raw literals and removes a cleared optional timeout', () => {
    const onUpdate = vi.fn();
    renderWithProviders(
      <FormInspector
        node={{ id: 'f', type: 'form', timeout: 'invalid' }}
        index={0}
        fieldViolations={
          new Map([
            [
              'timeout',
              [{ code: 'invalid_timeout', path: '/nodes/0/timeout', message: 'server validation' }],
            ],
          ])
        }
        onUpdate={onUpdate}
      />,
    );
    const input = screen.getByRole('textbox', { name: 'Таймаут формы (необязательно)' });
    expect(input).toHaveAttribute('aria-invalid', 'true');
    expect(screen.getByRole('alert')).toBeVisible();
    const describedBy = input.getAttribute('aria-describedby')?.split(' ') ?? [];
    expect(describedBy).toHaveLength(2);
    expect(document.getElementById(describedBy[0] ?? '')).toHaveTextContent('таймаут');
    expect(document.getElementById(describedBy[1] ?? '')).toBe(screen.getByRole('alert'));
    fireEvent.change(input, { target: { value: '{{ form.duration }}' } });
    expect(onUpdate).toHaveBeenLastCalledWith({ timeout: '{{ form.duration }}' }, 'node:f:timeout');
    fireEvent.change(input, { target: { value: '' } });
    expect(onUpdate).toHaveBeenLastCalledWith({ timeout: undefined }, 'node:f:timeout');
  });
});
