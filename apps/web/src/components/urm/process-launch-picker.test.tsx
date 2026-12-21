import { fireEvent, screen } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { api } from '@/api';
import { renderPeople } from '@/test/people-render';
import { ProcessLaunchPicker } from './process-launch-picker';

const session = vi.hoisted(() => ({ permissions: ['runs.start', 'access.manage'] }));
vi.mock('@/hooks/use-session', () => ({
  useSession: () => ({ can: (permission: string) => session.permissions.includes(permission) }),
}));
vi.mock('./process-launch-dialog', () => ({
  ProcessLaunchDialog: ({ name }: { name: string }) => (
    <div role="dialog">Pinned launch form: {name}</div>
  ),
}));

beforeEach(() => {
  vi.restoreAllMocks();
  session.permissions = ['runs.start', 'access.manage'];
});

it('loads only published choices and reuses the existing launch form without publication rights', async () => {
  const choices = vi.spyOn(api, 'listTemplates').mockResolvedValue([
    {
      name: 'organisation-access-request',
      display_title: 'Organisation access request',
      is_system: false,
      category: 'access',
      revision: 3,
      published: true,
      updated_at: '2026-10-08T00:00:00Z',
    },
  ]);
  const onOpenChange = vi.fn<(open: boolean) => void>();
  renderPeople(<ProcessLaunchPicker open onOpenChange={onOpenChange} />, { withSession: false });
  fireEvent.click(
    await screen.findByRole('button', {
      name: 'Organisation access request organisation-access-request',
    }),
  );
  expect(choices).toHaveBeenCalledExactlyOnceWith({ published_only: true });
  expect(screen.getByRole('dialog')).toHaveTextContent(
    'Pinned launch form: organisation-access-request',
  );
  expect(session.permissions).not.toContain('templates.publish');
});

it('does not load choices after launch permission is absent', () => {
  session.permissions = ['access.manage'];
  const choices = vi.spyOn(api, 'listTemplates');
  renderPeople(<ProcessLaunchPicker open onOpenChange={vi.fn()} />, { withSession: false });
  expect(choices).not.toHaveBeenCalled();
  expect(
    screen.queryByRole('button', { name: 'organisation-access-request' }),
  ).not.toBeInTheDocument();
});

it('keeps draft-only and failed loads out of the selectable catalog', async () => {
  vi.spyOn(api, 'listTemplates').mockResolvedValue([]);
  renderPeople(<ProcessLaunchPicker open onOpenChange={vi.fn()} />, { withSession: false });
  expect(
    await screen.findByText(
      'Нет опубликованных процессов. Автор должен настроить и опубликовать процесс.',
    ),
  ).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Pinned launch form' })).not.toBeInTheDocument();
});

it('filters resource catalog by observation and needs source permission, not access permission', async () => {
  session.permissions = ['runs.start', 'sources.manage'];
  const base = {
    display_title: 'Process',
    is_system: false,
    category: 'access',
    revision: 3,
    published: true,
    updated_at: '2026-10-08T00:00:00Z',
  };
  const choices = vi.spyOn(api, 'listTemplates').mockResolvedValue([
    {
      ...base,
      name: 'compatible',
      resource_context: {
        accepts: [{ provider_kind: 'directory.ldap', resource_type: 'user' }],
        bindings: { source_id: 'source', resource_type: 'type', external_id: 'external' },
        plan_nodes: [],
      },
    },
    { ...base, name: 'undeclared' },
  ]);
  renderPeople(
    <ProcessLaunchPicker
      open
      onOpenChange={vi.fn()}
      context={{
        kind: 'resource',
        ref: { source_id: 'uuid', resource_type: 'user', external_id: 'one' },
        observation_id: 'observation',
        label: 'one',
      }}
    />,
    { withSession: false },
  );
  expect(await screen.findByRole('button', { name: 'Process compatible' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'undeclared' })).toBeNull();
  expect(choices).toHaveBeenCalledWith({
    published_only: true,
    resource_observation_id: 'observation',
  });
});

it('searches title and name, clears the query, and resets it on close', async () => {
  const base = {
    display_title: 'Access request',
    is_system: false,
    category: 'access',
    revision: 3,
    published: true,
    updated_at: '2026-10-08T00:00:00Z',
  };
  vi.spyOn(api, 'listTemplates').mockResolvedValue([
    { ...base, name: 'access-one' },
    { ...base, name: 'access-two' },
    { ...base, name: 'draft', published: false },
  ]);
  const onOpenChange = vi.fn();
  renderPeople(<ProcessLaunchPicker open onOpenChange={onOpenChange} />, {
    withSession: false,
  });
  const search = await screen.findByRole('textbox', { name: 'Поиск по названию или коду…' });
  expect(screen.getByRole('button', { name: 'Access request access-one' })).toBeVisible();
  expect(screen.getByRole('button', { name: 'Access request access-two' })).toBeVisible();
  expect(screen.queryByRole('button', { name: 'Access request draft' })).toBeNull();
  fireEvent.change(search, { target: { value: 'TWO' } });
  expect(screen.queryByRole('button', { name: 'Access request access-one' })).toBeNull();
  expect(screen.getByRole('button', { name: 'Access request access-two' })).toBeVisible();
  fireEvent.change(search, { target: { value: 'missing' } });
  expect(screen.getByRole('status')).toHaveTextContent('Ничего не найдено');
  fireEvent.click(screen.getByRole('button', { name: 'Очистить поиск' }));
  fireEvent.change(search, { target: { value: 'request' } });
  expect(screen.getByRole('button', { name: 'Access request access-one' })).toBeVisible();
  fireEvent.keyDown(document, { key: 'Escape' });
  expect(onOpenChange).toHaveBeenCalledWith(false);
  expect(screen.getByRole('textbox', { name: 'Поиск по названию или коду…' })).toHaveValue('');
});

it('denies resource catalog without source permission even with access permission', () => {
  session.permissions = ['runs.start', 'access.manage'];
  const choices = vi.spyOn(api, 'listTemplates');
  renderPeople(
    <ProcessLaunchPicker
      open
      onOpenChange={vi.fn()}
      context={{
        kind: 'resource',
        ref: { source_id: 'uuid', resource_type: 'user', external_id: 'one' },
        observation_id: 'read',
        label: 'one',
      }}
    />,
    { withSession: false },
  );
  expect(screen.getByText('sources.manage')).toBeVisible();
  expect(choices).not.toHaveBeenCalled();
});
