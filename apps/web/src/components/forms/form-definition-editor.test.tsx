import { beforeEach, expect, it, vi } from 'vitest';
import { useState } from 'react';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createApiMock } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { SessionContext, type SessionValue } from '@/hooks/use-session';
import { FormDefinitionEditor } from './form-definition-editor';
import type { FormDraft } from './form-editor-model';

function DraftAccessory({
  draft,
  onChange,
  label,
}: Readonly<{
  draft: FormDraft;
  onChange: (draft: FormDraft) => void;
  label: string;
}>) {
  const [note, setNote] = useState('');
  return (
    <>
      <input
        aria-label="Accessory note"
        value={note}
        onChange={(event) => {
          setNote(event.target.value);
        }}
      />
      <output>
        {label}: {draft.title}
      </output>
      <button
        type="button"
        onClick={() => {
          onChange({ ...draft, title: 'From accessory' });
        }}
      >
        Update accessory draft
      </button>
    </>
  );
}

function SchemaAccessory({ schema: value, label }: Readonly<{ schema: unknown; label: string }>) {
  return (
    <output data-testid="accessory-schema">
      {label}: {JSON.stringify(value)}
    </output>
  );
}

const { getForm, listForms } = vi.hoisted(() => ({ getForm: vi.fn(), listForms: vi.fn() }));
vi.mock('@/api', (original) => createApiMock(original, { getForm, listForms }));
const schema = {
  type: 'object',
  title: 'Shared',
  properties: {},
  required: [],
  additionalProperties: false,
};
const value = { kind: 'catalog' as const, name: 'shared' };
beforeEach(() => {
  vi.clearAllMocks();
  listForms.mockResolvedValue({ items: [], total: 0 });
});

it.each([{ published: false }])('does not apply an unpublished selection %j', async (selected) => {
  getForm.mockResolvedValue({ ...selected, schema });
  renderWithProviders(
    <FormDefinitionEditor
      value={value}
      title="Shared"
      missingMessage="Missing"
      readOnly={false}
      onApply={vi.fn()}
      onClose={vi.fn()}
    />,
  );
  await waitFor(() => {
    expect(getForm).toHaveBeenCalledWith('shared');
  });
  expect(screen.getByRole('button', { name: 'Применить к черновику' })).toBeDisabled();
  expect(screen.queryByRole('region', { name: 'Предпросмотр' })).toBeNull();
});

it('applies the current catalog reference only after readiness and keeps Cancel independent', async () => {
  getForm.mockResolvedValue({ published: true, schema });
  const onApply = vi.fn();
  const onClose = vi.fn();
  renderWithProviders(
    <FormDefinitionEditor
      value={value}
      title="Shared"
      missingMessage="Missing"
      readOnly={false}
      onApply={onApply}
      onClose={onClose}
    />,
  );
  await waitFor(() => {
    expect(screen.getByRole('button', { name: 'Применить к черновику' })).toBeEnabled();
  });
  await userEvent.click(screen.getByRole('button', { name: 'Отмена' }));
  expect(onClose).toHaveBeenCalledOnce();
  expect(onApply).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole('button', { name: 'Применить к черновику' }));
  expect(onApply).toHaveBeenCalledWith(value);
});

it('does not fetch a protected schema without publication permission', () => {
  renderWithProviders(
    <SessionContext.Provider
      value={{ me: null, query: {} as SessionValue['query'], can: () => false }}
    >
      <FormDefinitionEditor
        value={value}
        title="Shared"
        missingMessage="Missing"
        readOnly
        onApply={vi.fn()}
        onClose={vi.fn()}
      />
    </SessionContext.Provider>,
    { withSession: false },
  );
  expect(getForm).not.toHaveBeenCalled();
  expect(screen.queryByRole('button', { name: 'Применить к черновику' })).toBeNull();
});

it('keeps accessory identity and local state while passing updated editor state and caller data', async () => {
  const onApply = vi.fn();
  const props = {
    value: { kind: 'inline' as const, schema },
    title: 'Shared',
    missingMessage: 'Missing',
    readOnly: false,
    onApply,
    onClose: vi.fn(),
  };
  function Harness() {
    const [label, setLabel] = useState('First');
    return (
      <>
        <button
          type="button"
          onClick={() => {
            setLabel('Second');
          }}
        >
          Update caller data
        </button>
        <FormDefinitionEditor
          {...props}
          inlineAccessory={{ component: DraftAccessory, props: { label } }}
          schemaAccessory={{ component: SchemaAccessory, props: { label: 'Preview' } }}
        />
      </>
    );
  }
  renderWithProviders(<Harness />);
  const note = screen.getByRole('textbox', { name: 'Accessory note' });
  await userEvent.type(note, 'Keep local state');
  await userEvent.clear(screen.getByRole('textbox', { name: 'Название' }));
  await userEvent.type(screen.getByRole('textbox', { name: 'Название' }), 'Edited');
  expect(note).toHaveValue('Keep local state');
  expect(screen.getByText('First: Edited')).toBeVisible();
  expect(screen.getByTestId('accessory-schema')).toHaveTextContent('Edited');
  await userEvent.click(screen.getByRole('button', { name: 'Update caller data' }));
  expect(screen.getByRole('textbox', { name: 'Accessory note' })).toBe(note);
  expect(note).toHaveValue('Keep local state');
  expect(screen.getByText('Second: Edited')).toBeVisible();
  await userEvent.click(screen.getByRole('button', { name: 'Update accessory draft' }));
  expect(screen.getByTestId('accessory-schema')).toHaveTextContent('From accessory');
  await userEvent.click(screen.getByRole('button', { name: 'Применить к черновику' }));
  expect(onApply).toHaveBeenCalledOnce();
  expect(onApply.mock.lastCall?.[0]).toMatchObject({ schema: { title: 'From accessory' } });
});
