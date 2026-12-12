import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, expect, it, vi } from 'vitest';
import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { renderRoutePage } from '@/test/render-route';
import * as RouteModule from '@/routes/processes.catalog.forms.$name';
import { schemaObject } from './schema-model';

const { getForm, updateForm, listSources, listSourceGroups } = vi.hoisted(() => ({
  getForm: vi.fn(),
  updateForm: vi.fn(),
  listSources: vi.fn(),
  listSourceGroups: vi.fn(),
}));
vi.mock('@tanstack/react-router', () =>
  createRouterMock({
    pathname: '/processes/catalog/forms/onboarding',
    params: { name: 'onboarding' },
  }),
);
vi.mock('@/api', (original) =>
  createApiMock(original, { getForm, updateForm, listSources, listSourceGroups }),
);
vi.mock('@/components/urm/app-shell', () => appShellMock);

const sourceId = 'f31c19d9-bb1f-41b2-876e-71daf59878f1';
beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'ru');
  listSources.mockResolvedValue([{ id: sourceId, name: 'directory', kind: 'ldap' }]);
  listSourceGroups.mockResolvedValue({ items: [], total: 0 });
});

it.each(['select', 'list'] as const)(
  'saves and reopens a %s source choice by UUID',
  async (kind) => {
    const choices = { enum: ['existing'], 'x-urm-enum-labels': ['Existing'] };
    const property =
      kind === 'list'
        ? {
            type: 'array',
            title: 'Choice',
            items: { type: 'string', ...choices },
            uniqueItems: true,
          }
        : { type: 'string', title: 'Choice', ...choices };
    const form = {
      id: 'f1',
      name: 'onboarding',
      revision: 3,
      published: false,
      schema: {
        type: 'object',
        title: 'Onboarding',
        properties: { choice: property },
        required: [],
        additionalProperties: false,
      },
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    };
    getForm.mockResolvedValue(form);
    updateForm.mockImplementation((_name, body: { schema: unknown }) =>
      Promise.resolve({ ...form, revision: 4, schema: body.schema }),
    );
    renderRoutePage(RouteModule);
    await userEvent.click(await screen.findByRole('button', { name: 'Настроить поле «Choice»' }));
    await userEvent.click(screen.getByRole('button', { name: 'Варианты из ресурсов' }));
    await userEvent.click(await screen.findByRole('checkbox', { name: 'directory · ldap' }));
    await userEvent.click(screen.getByRole('button', { name: 'Группы' }));
    await waitFor(() => {
      expect(listSourceGroups).toHaveBeenCalledWith('directory', { limit: 20, offset: 0 });
    });
    await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
    await waitFor(() => {
      expect(updateForm).toHaveBeenCalledOnce();
    });
    const savedBody: unknown = updateForm.mock.calls[0]?.[1];
    const saved = schemaObject(schemaObject(schemaObject(savedBody)?.schema)?.properties)?.choice;
    const savedProperty = kind === 'list' ? schemaObject(saved)?.items : saved;
    expect(savedProperty).toMatchObject({
      enum: ['existing', sourceId],
      'x-urm-enum-labels': ['Existing', 'directory · ldap'],
    });
    await userEvent.click(screen.getByRole('button', { name: 'Настроить поле «Choice»' }));
    await userEvent.click(screen.getByRole('button', { name: 'Варианты из ресурсов' }));
    const picker = screen.getByRole('button', { name: 'Варианты из ресурсов' }).closest('section');
    if (!picker) throw new Error('Resource picker missing');
    const source = await within(picker).findByRole('checkbox', { name: 'directory · ldap' });
    expect(source).toBeChecked();
    await userEvent.click(source);
    await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
    await waitFor(() => {
      expect(updateForm).toHaveBeenCalledTimes(2);
    });
    const removedBody: unknown = updateForm.mock.calls[1]?.[1];
    const removed = schemaObject(
      schemaObject(schemaObject(removedBody)?.schema)?.properties,
    )?.choice;
    expect(schemaObject(kind === 'list' ? schemaObject(removed)?.items : removed)?.enum).toEqual([
      'existing',
    ]);
  },
);
