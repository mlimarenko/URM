import { useState } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createApiMock } from '@/test/mocks';
import { renderWithProviders } from '@/test/render';
import { SessionContext, type SessionValue } from '@/hooks/use-session';
import type { ResourceTypeSpec } from '@/api';
import { ResourceChoicePicker } from './resource-choice-picker';
import {
  formSchemaFromDraft,
  formDraftFromSchema,
  newFormField,
  type FormFieldDraft,
} from './form-editor-model';
import { fieldValue, schemaObject } from './schema-model';

const { listSources, listSourceGroups, listProviders, readResource } = vi.hoisted(() => ({
  listSources: vi.fn(),
  listSourceGroups: vi.fn(),
  listProviders: vi.fn(),
  readResource: vi.fn(),
}));
vi.mock('@/api', (original) =>
  createApiMock(original, { listSources, listSourceGroups, listProviders, readResource }),
);
const initial = { ...newFormField(), kind: 'list' as const, name: 'groups', title: 'Groups' };
function Harness({ initialField = initial }: Readonly<{ initialField?: FormFieldDraft }>) {
  const [field, setField] = useState<FormFieldDraft>(initialField);
  return (
    <>
      <ResourceChoicePicker field={field} onChange={setField} />
      <output aria-label="Published schema">
        {JSON.stringify(formSchemaFromDraft({ title: 'Form', description: '', fields: [field] }))}
      </output>
    </>
  );
}

const sourceId = 'f31c19d9-bb1f-41b2-876e-71daf59878f1';
const ouType: ResourceTypeSpec = {
  name: 'ou',
  title: 'Organizational units',
  identity_attribute: 'id',
  read: { list: true, get: true, search: true },
  attributes: [
    {
      name: 'id',
      title: 'ID',
      value_type: 'string',
      nullable: false,
      mutable: false,
      visibility: 'public',
      mutation_class: 'protected',
    },
    {
      name: 'name',
      title: 'Name',
      value_type: 'string',
      nullable: false,
      mutable: true,
      visibility: 'public',
      mutation_class: 'ordinary',
    },
  ],
  operations: [],
};

beforeEach(() => {
  vi.clearAllMocks();
  listSources.mockResolvedValue([
    {
      id: sourceId,
      name: 'directory',
      kind: 'ldap',
      config: { private: 'must-not-copy' },
    },
  ]);
  listProviders.mockResolvedValue([
    { kind: 'ldap', resources: { version: 1, probe: false, types: [ouType] } },
  ]);
  readResource.mockImplementation(
    (_name: string, request: { kind: string; source_id: string; resource_type: string }) => {
      if (request.kind !== 'list') throw new Error('Expected list');
      const label = request.source_id === sourceId ? 'Finance OU' : 'Branch OU';
      return Promise.resolve({
        id: `read-${request.source_id}`,
        status: 'succeeded',
        expires_at: '',
        error: null,
        result: {
          items: [
            {
              ref: {
                source_id: request.source_id,
                resource_type: request.resource_type,
                external_id: 'ou-1',
              },
              attributes: { id: 'ou-1', name: label },
              redacted_fields: [],
              unavailable_fields: [],
              supported_operations: [],
              version: null,
              freshness: { origin: 'live', observed_at: '2026-11-01T00:00:00Z', expires_at: null },
            },
          ],
          next_cursor: null,
          freshness: { origin: 'live', observed_at: '2026-11-01T00:00:00Z', expires_at: null },
        },
      });
    },
  );
  listSourceGroups.mockImplementation((_source, query: { offset: number }) =>
    Promise.resolve({
      items:
        query.offset === 0
          ? [
              {
                id: 'staff',
                external_id: '550e8400-e29b-41d4-a716-446655440001',
                locator_dn: 'cn=staff,dc=example',
                display_name: 'Staff',
                management_available: true,
              },
              {
                id: 'unmanaged',
                external_id: '550e8400-e29b-41d4-a716-446655440002',
                locator_dn: 'cn=unmanaged,dc=example',
                display_name: 'Unmanaged',
                management_available: false,
              },
              {
                id: 'missing',
                external_id: '550e8400-e29b-41d4-a716-446655440003',
                locator_dn: 'cn=missing,dc=example',
                display_name: 'Missing',
                management_available: false,
              },
            ]
          : [
              {
                id: 'ops',
                external_id: '550e8400-e29b-41d4-a716-446655440004',
                locator_dn: 'cn=ops,dc=example',
                display_name: 'Operations',
                management_available: true,
              },
            ],
      total: 21,
    }),
  );
});

describe('author resource choices', () => {
  it.each(['select', 'list'] as const)(
    'preserves exact retained %s enum literals when adding and removing resources',
    async (kind) => {
      const choices = { enum: ['alpha\nbeta'] };
      const draft = formDraftFromSchema({
        type: 'object',
        title: 'Form',
        properties: {
          choice: {
            title: 'Choice',
            ...(kind === 'list'
              ? { type: 'array', items: { type: 'string', ...choices }, uniqueItems: true }
              : { type: 'string', ...choices }),
          },
        },
      });
      const field = draft.fields[0];
      if (!field) throw new Error('Choice field missing');
      renderWithProviders(<Harness initialField={field} />);
      await userEvent.click(screen.getByRole('button', { name: 'Варианты из ресурсов' }));
      const source = await screen.findByRole('checkbox', { name: 'directory · ldap' });
      await userEvent.click(source);
      const published: unknown = JSON.parse(screen.getByLabelText('Published schema').textContent);
      const property = schemaObject(fieldValue(schemaObject(published)?.properties, 'choice'));
      const publishedChoices = kind === 'list' ? schemaObject(property?.items) : property;
      expect(publishedChoices?.enum).toEqual([
        'alpha\nbeta',
        'f31c19d9-bb1f-41b2-876e-71daf59878f1',
      ]);
      expect(publishedChoices?.['x-urm-enum-labels']).toEqual(['alpha beta', 'directory · ldap']);
      await userEvent.click(source);
      const removed: unknown = JSON.parse(screen.getByLabelText('Published schema').textContent);
      const retained = schemaObject(fieldValue(schemaObject(removed)?.properties, 'choice'));
      expect((kind === 'list' ? schemaObject(retained?.items) : retained)?.enum).toEqual([
        'alpha\nbeta',
      ]);
    },
  );

  it('reads sources but never groups with sources.manage alone', async () => {
    renderWithProviders(
      <SessionContext.Provider
        value={{
          me: null,
          query: {} as SessionValue['query'],
          can: (permission) => permission === 'sources.manage',
        }}
      >
        <Harness />
      </SessionContext.Provider>,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Варианты из ресурсов' }));
    await userEvent.click(await screen.findByRole('checkbox', { name: 'directory · ldap' }));
    expect(listSources).toHaveBeenCalledOnce();
    expect(screen.queryByRole('button', { name: 'Группы' })).toBeNull();
    expect(listSourceGroups).not.toHaveBeenCalled();
  });

  it('reads authorized groups from an explicit source name without listing sources with access.manage alone', async () => {
    renderWithProviders(
      <SessionContext.Provider
        value={{
          me: null,
          query: {} as SessionValue['query'],
          can: (permission) => permission === 'access.manage',
        }}
      >
        <Harness />
      </SessionContext.Provider>,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Варианты из ресурсов' }));
    await userEvent.type(
      screen.getByRole('textbox', { name: 'Источники · Название' }),
      'directory',
    );
    expect(listSourceGroups).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: 'Группы' }));
    await screen.findByRole('checkbox', { name: 'Staff · 550e8400-e29b-41d4-a716-446655440001' });
    expect(listSourceGroups).toHaveBeenCalledWith('directory', { limit: 20, offset: 0 });
    expect(listSources).not.toHaveBeenCalled();
  });
  it('never reads resources without author permissions', () => {
    renderWithProviders(
      <SessionContext.Provider
        value={{ me: null, query: {} as SessionValue['query'], can: () => false }}
      >
        <Harness />
      </SessionContext.Provider>,
    );
    expect(screen.queryByRole('button', { name: 'Варианты из ресурсов' })).toBeNull();
    expect(listSources).not.toHaveBeenCalled();
    expect(listSourceGroups).not.toHaveBeenCalled();
  });

  it('does not allow a read-only group as a resource choice', async () => {
    renderWithProviders(<Harness />);
    await userEvent.click(screen.getByRole('button', { name: 'Варианты из ресурсов' }));
    await screen.findByText('directory · ldap');
    await userEvent.click(screen.getByRole('button', { name: 'Группы' }));
    expect(
      await screen.findByRole('checkbox', {
        name: 'Missing · 550e8400-e29b-41d4-a716-446655440003',
      }),
    ).toBeDisabled();
    expect(screen.getByLabelText('Published schema')).not.toHaveTextContent('cn=missing');
  });

  it('freezes only the selected subset and labels across group pages without source config', async () => {
    renderWithProviders(<Harness />);
    expect(listSources).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: 'Варианты из ресурсов' }));
    await screen.findByText('directory · ldap');
    await userEvent.click(screen.getByRole('button', { name: 'Группы' }));
    await userEvent.click(
      await screen.findByRole('checkbox', { name: 'Staff · 550e8400-e29b-41d4-a716-446655440001' }),
    );
    expect(
      screen.getByRole('checkbox', { name: 'Unmanaged · 550e8400-e29b-41d4-a716-446655440002' }),
    ).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Вперёд' }));
    await waitFor(() => {
      expect(listSourceGroups).toHaveBeenLastCalledWith('directory', { limit: 20, offset: 20 });
    });
    await userEvent.click(
      await screen.findByRole('checkbox', {
        name: 'Operations · 550e8400-e29b-41d4-a716-446655440004',
      }),
    );
    const schema: unknown = JSON.parse(screen.getByLabelText('Published schema').textContent);
    const root = schemaObject(schema);
    const field = schemaObject(fieldValue(root?.properties, 'groups'));
    expect(field?.items).toEqual({
      type: 'string',
      enum: ['550e8400-e29b-41d4-a716-446655440001', '550e8400-e29b-41d4-a716-446655440004'],
      'x-urm-enum-labels': ['Staff', 'Operations'],
    });
    expect(JSON.stringify(schema)).not.toContain('must-not-copy');
    expect(JSON.stringify(schema)).not.toContain('550e8400-e29b-41d4-a716-446655440002');
    expect(JSON.stringify(schema)).not.toContain('cn=staff');
    await userEvent.type(screen.getByRole('searchbox', { name: 'Поиск групп' }), 'ops');
    await waitFor(() => {
      expect(listSourceGroups).toHaveBeenLastCalledWith('directory', {
        q: 'ops',
        limit: 20,
        offset: 0,
      });
    });
  });
});

describe('managed resource enum choices', () => {
  async function chooseOu() {
    await userEvent.click(screen.getByRole('button', { name: 'Варианты из ресурсов' }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Источник объектов' }));
    await userEvent.click(await screen.findByRole('option', { name: 'directory' }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Тип объектов' }));
    await userEvent.click(await screen.findByRole('option', { name: 'Organizational units' }));
  }

  it('stores the exact OU id with its readable name and removes it on uncheck', async () => {
    renderWithProviders(<Harness />);
    await chooseOu();
    const choice = await screen.findByRole('checkbox', { name: 'Finance OU' });
    await userEvent.click(choice);
    let schema: unknown = JSON.parse(screen.getByLabelText('Published schema').textContent);
    let field = schemaObject(fieldValue(schemaObject(schema)?.properties, 'groups'));
    expect(field?.items).toEqual({
      type: 'string',
      enum: ['ou-1'],
      'x-urm-enum-labels': ['Finance OU'],
    });
    expect(JSON.stringify(schema)).not.toContain('must-not-copy');
    await userEvent.click(choice);
    schema = JSON.parse(screen.getByLabelText('Published schema').textContent);
    field = schemaObject(fieldValue(schemaObject(schema)?.properties, 'groups'));
    expect(field?.items).toEqual({ type: 'string' });
  });

  it('refuses a same-id choice from another source instead of renaming it', async () => {
    listSources.mockResolvedValue([
      { id: sourceId, name: 'directory', kind: 'ldap', config: {} },
      { id: 'branch-source', name: 'branch', kind: 'ldap', config: {} },
    ]);
    renderWithProviders(<Harness />);
    await chooseOu();
    await userEvent.click(await screen.findByRole('checkbox', { name: 'Finance OU' }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Источник объектов' }));
    await userEvent.click(await screen.findByRole('option', { name: 'branch' }));
    await userEvent.click(screen.getByRole('combobox', { name: 'Тип объектов' }));
    await userEvent.click(await screen.findByRole('option', { name: 'Organizational units' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Этот идентификатор уже выбран с другим именем',
    );
    const schema: unknown = JSON.parse(screen.getByLabelText('Published schema').textContent);
    const field = schemaObject(fieldValue(schemaObject(schema)?.properties, 'groups'));
    expect(field?.items).toEqual({
      type: 'string',
      enum: ['ou-1'],
      'x-urm-enum-labels': ['Finance OU'],
    });
  });

  it('shows a read error without changing the frozen choices', async () => {
    readResource.mockRejectedValue(new Error('read failed'));
    renderWithProviders(<Harness />);
    await chooseOu();
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(screen.getByLabelText('Published schema')).not.toHaveTextContent('ou-1');
  });
});
