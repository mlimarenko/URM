import { useState } from 'react';
import { beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { renderHook, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import userEvent from '@testing-library/user-event';
import { createApiMock } from '@/test/mocks';
import { useResourcePage } from '@/components/urm/resource-selection';
import { api, type ResourceRef, type Source, type ResourceTypeSpec } from '@/api';
import { renderWithProviders } from '@/test/render';
import { SessionContext, type SessionValue } from '@/hooks/use-session';
import { SchemaForm } from './schema-form';
import { resourceReferenceSchema, supportsSchema, requiredFieldsPresent } from './schema-model';

vi.mock('@/api', (original) =>
  createApiMock(original, {
    listSources: vi.fn(),
    listProviders: vi.fn(),
    readResource: vi.fn(),
  }),
);
const source: Source = {
  id: '07351266-63b4-4b03-977a-56d21e59a319',
  name: 'Display name',
  kind: 'fixture',
  config: {},
  can_create_person: false,
  requires_person_approval: false,
  sync_requested_at: null,
  created_at: '',
  updated_at: '',
};
const type: ResourceTypeSpec = {
  name: 'user',
  title: 'Users',
  identity_attribute: 'id',
  attributes: [],
  operations: [],
  read: { get: true, list: true, search: true },
};
const ref: ResourceRef = {
  source_id: source.id,
  resource_type: 'user',
  external_id: 'opaque-member',
};
const schema = {
  type: 'object',
  required: ['references'],
  properties: {
    references: {
      type: 'array',
      title: 'References',
      items: resourceReferenceSchema,
      uniqueItems: true,
    },
  },
};
const changed = vi.fn();
function Form() {
  const [value, setValue] = useState({});
  return (
    <SchemaForm
      schema={schema}
      value={value}
      secretNames={[]}
      attempted
      onChange={(next) => {
        changed(next);
        setValue(next);
      }}
    />
  );
}
beforeAll(() => {
  Element.prototype.hasPointerCapture = () => false;
  Element.prototype.setPointerCapture = () => undefined;
  Element.prototype.releasePointerCapture = () => undefined;
  Element.prototype.scrollIntoView = () => undefined;
});
beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(api.listSources).mockResolvedValue([source]);
  vi.mocked(api.listProviders).mockResolvedValue([
    {
      kind: 'fixture',
      package: 'fixture',
      content_digest: 'fixture',
      config_schema: {},
      resources: { version: 1, probe: true, types: [type] },
    },
  ]);
  vi.mocked(api.readResource).mockResolvedValue({
    id: 'read-id',
    expires_at: '',
    status: 'succeeded',
    error: null,
    result: {
      items: [
        {
          ref,
          attributes: {},
          version: null,
          redacted_fields: [],
          unavailable_fields: [],
          supported_operations: [],
          freshness: { origin: 'live', observed_at: '', expires_at: null },
        },
      ],
      next_cursor: null,
      freshness: { origin: 'live', observed_at: '', expires_at: null },
    },
  });
});
async function selectCollection() {
  await userEvent.click(screen.getByRole('combobox', { name: 'Источник ссылки' }));
  await userEvent.click(await screen.findByRole('option', { name: 'Display name' }));
  await userEvent.click(screen.getByRole('combobox', { name: 'Тип ресурса' }));
  await userEvent.click(await screen.findByRole('option', { name: 'Users' }));
}

it('loads reference candidates through the shared collection identity guard', async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const { result } = renderHook(() => useResourcePage(source, type, '', null), {
    wrapper: ({ children }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    ),
  });
  await waitFor(() => {
    expect(result.current.isFetching).toBe(false);
  });
  expect(result.current.error).toBeNull();
  expect(result.current.data?.items[0]?.ref).toEqual(ref);
});

it('emits exact immutable refs from the shared form and retains an explicit empty list', async () => {
  renderWithProviders(<Form />);
  expect(api.readResource).not.toHaveBeenCalled();
  await selectCollection();
  await userEvent.click(await screen.findByRole('checkbox', { name: 'Выбрать opaque-member' }));
  expect(changed).toHaveBeenLastCalledWith({ references: [ref] });
  expect(api.readResource).toHaveBeenCalledWith(
    'Display name',
    expect.objectContaining({
      kind: 'list',
      source_id: source.id,
      resource_type: 'user',
    }),
    expect.any(AbortSignal),
  );
  await userEvent.click(screen.getByRole('button', { name: 'Убрать ссылку opaque-member' }));
  expect(changed).toHaveBeenLastCalledWith({ references: [] });
});

it('rejects mismatched collection results without adding a wrong-source reference', async () => {
  const result = await api.readResource('fixture', { kind: 'get', ref });
  if (!result.result || !('items' in result.result)) throw new Error('fixture');
  const first = result.result.items[0];
  if (!first) throw new Error('Missing fixture item');
  first.ref = { ...ref, source_id: 'other-source' };
  vi.mocked(api.readResource).mockResolvedValue(result);
  renderWithProviders(<Form />);
  await selectCollection();
  await waitFor(() => {
    expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
  });
  await screen.findByRole('button', { name: /Повторить/ });
  expect(changed).not.toHaveBeenCalled();
});

it('does not read resources without the source permission', () => {
  renderWithProviders(
    <SessionContext.Provider
      value={{ can: () => false, me: null, query: {} as SessionValue['query'] }}
    >
      <Form />
    </SessionContext.Provider>,
  );
  expect(api.listSources).not.toHaveBeenCalled();
  expect(api.listProviders).not.toHaveBeenCalled();
  expect(api.readResource).not.toHaveBeenCalled();
  expect(screen.queryByRole('combobox')).not.toBeInTheDocument();
});

it('limits object-array support to the explicit complete reference projection', () => {
  expect(supportsSchema(schema)).toBe(true);
  expect(supportsSchema({ ...schema.properties.references, format: 'password' })).toBe(false);
  expect(requiredFieldsPresent(schema, { references: [ref] })).toBe(true);
  expect(requiredFieldsPresent(schema, { references: [ref, ref] })).toBe(false);
  expect(requiredFieldsPresent(schema, { references: [{ ...ref, external_id: '' }] })).toBe(false);
  expect(requiredFieldsPresent(schema, { references: ['opaque-member'] })).toBe(false);
  expect(
    supportsSchema({
      type: 'array',
      items: { type: 'object', properties: { title: { type: 'string' } } },
    }),
  ).toBe(false);
  expect(
    supportsSchema({
      ...resourceReferenceSchema,
      properties: {
        ...resourceReferenceSchema.properties,
        external_id: { type: 'string', writeOnly: true },
      },
    }),
  ).toBe(false);
});
