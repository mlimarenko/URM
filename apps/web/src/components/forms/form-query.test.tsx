import { act, screen, waitFor } from '@testing-library/react';
import { useState } from 'react';
import userEvent from '@testing-library/user-event';
import { beforeEach, expect, it, vi } from 'vitest';
import type { LaunchForm } from '@/api';
import { renderWithProviders } from '@/test/render';
import { FormDefinitionEditor } from './form-definition-editor';
import { useCatalogFormSchemas } from './form-query';

const { getForm } = vi.hoisted(() => ({ getForm: vi.fn() }));
vi.mock('@/api', async (original) =>
  (await import('@/test/mocks')).createApiMock(original, { getForm }),
);
const schema = {
  type: 'object',
  title: 'Request',
  properties: { count: { type: 'integer' } },
  required: ['count'],
};
const reference = { kind: 'catalog' as const, name: 'request' };
function Schemas({
  forms,
  allowed = true,
}: Readonly<{ forms: readonly LaunchForm[]; allowed?: boolean }>) {
  const state = useCatalogFormSchemas(forms, allowed);
  return (
    <>
      {state.pending ? <p role="status">Loading forms</p> : null}
      {state.unavailable ? <p role="alert">Unavailable forms</p> : null}
      {forms.map((form, index) => (
        <pre key={String(index)} data-testid={`schema-${String(index)}`}>
          {state.schemaFor(form) === undefined
            ? 'unavailable'
            : JSON.stringify(state.schemaFor(form))}
        </pre>
      ))}
    </>
  );
}
beforeEach(() => {
  vi.clearAllMocks();
});
it('deduplicates names and starts distinct current-form reads concurrently', async () => {
  const complete = new Map<string, (value: unknown) => void>();
  getForm.mockImplementation(
    (name: string) =>
      new Promise((resolve) => {
        complete.set(name, resolve);
      }),
  );
  renderWithProviders(
    <Schemas forms={[reference, reference, { kind: 'catalog', name: 'other' }]} />,
  );
  await waitFor(() => {
    expect(getForm).toHaveBeenCalledTimes(2);
  });
  expect(getForm).toHaveBeenCalledWith('request');
  expect(getForm).toHaveBeenCalledWith('other');
  expect(screen.getByRole('status')).toBeInTheDocument();
  await act(() => {
    complete.get('request')?.({ schema, published: true });
    complete.get('other')?.({ schema: { ...schema, title: 'Other' }, published: true });
    return Promise.resolve();
  });
  await waitFor(() => {
    expect(screen.queryByRole('status')).toBeNull();
  });
  expect(screen.getByTestId('schema-0')).toHaveTextContent('count');
  expect(screen.getByTestId('schema-1')).toHaveTextContent('count');
  expect(screen.getByTestId('schema-2')).toHaveTextContent('Other');
});
it('never offers an unpublished schema', async () => {
  getForm.mockResolvedValue({ schema, published: false });
  renderWithProviders(<Schemas forms={[reference]} />);
  expect(await screen.findByRole('alert')).toHaveTextContent('Unavailable forms');
  expect(screen.getByTestId('schema-0')).toHaveTextContent('unavailable');
});
it('marks a failed read unavailable', async () => {
  getForm.mockRejectedValue(new Error('Unavailable'));
  renderWithProviders(<Schemas forms={[reference]} />);
  expect(await screen.findByRole('alert')).toBeInTheDocument();
  expect(screen.getByTestId('schema-0')).toHaveTextContent('unavailable');
});
it('shares query identity with the definition editor', async () => {
  getForm.mockResolvedValue({ schema, published: true });
  renderWithProviders(
    <>
      <Schemas forms={[reference]} />
      <FormDefinitionEditor
        value={reference}
        readOnly
        title="Request"
        missingMessage="Missing"
        onApply={vi.fn()}
        onClose={vi.fn()}
      />
    </>,
  );
  await waitFor(() => {
    expect(screen.getByTestId('schema-0')).toHaveTextContent('count');
  });
  expect(getForm).toHaveBeenCalledTimes(1);
});
it('does not fetch protected or empty catalog selections and still resolves inline content', () => {
  renderWithProviders(
    <Schemas
      forms={[reference, { kind: 'inline', schema }, { kind: 'catalog', name: '' }]}
      allowed={false}
    />,
  );
  expect(getForm).not.toHaveBeenCalled();
  expect(screen.getByTestId('schema-0')).toHaveTextContent('unavailable');
  expect(screen.getByTestId('schema-1')).toHaveTextContent('count');
  expect(screen.queryByRole('status')).toBeNull();
});
it('does not retain a previous selection while another current form loads', async () => {
  let finish: ((value: unknown) => void) | undefined;
  getForm.mockImplementation((name: string) =>
    name === 'request'
      ? Promise.resolve({ schema, published: true })
      : new Promise((resolve) => {
          finish = resolve;
        }),
  );
  function Harness() {
    const [name, setName] = useState('request');
    return (
      <>
        <button
          type="button"
          onClick={() => {
            setName('other');
          }}
        >
          Change form
        </button>
        <Schemas forms={[{ kind: 'catalog', name }]} />
      </>
    );
  }
  renderWithProviders(<Harness />);
  await waitFor(() => {
    expect(screen.getByTestId('schema-0')).toHaveTextContent('count');
  });
  await userEvent.click(screen.getByRole('button', { name: 'Change form' }));
  expect(screen.getByTestId('schema-0')).toHaveTextContent('unavailable');
  await act(() => {
    finish?.({ schema: { ...schema, title: 'Changed' }, published: true });
    return Promise.resolve();
  });
  await waitFor(() => {
    expect(screen.getByTestId('schema-0')).toHaveTextContent('Changed');
  });
});
