import { appShellMock, createApiMock, createRouterMock } from '@/test/mocks';
import { renderRoutePage } from '@/test/render-route';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, expect, it, vi } from 'vitest';
import { ApiError } from '@/api';
import * as RouteModule from './processes.catalog.forms.$name';

const { getForm, updateForm, publishForm } = vi.hoisted(() => ({
  getForm: vi.fn(),
  updateForm: vi.fn(),
  publishForm: vi.fn(),
}));
vi.mock('@tanstack/react-router', () =>
  createRouterMock({
    pathname: '/processes/catalog/forms/onboarding',
    params: { name: 'onboarding' },
  }),
);
vi.mock('@/api', (original) => createApiMock(original, { getForm, updateForm, publishForm }));
vi.mock('@/components/urm/app-shell', () => appShellMock);
function form(overrides: Record<string, unknown> = {}) {
  return {
    id: 'f1',
    name: 'onboarding',
    revision: 3,
    published: false,
    schema: {
      type: 'object',
      title: 'Onboarding',
      properties: { login: { type: 'string', title: 'Login' } },
      required: [],
      additionalProperties: false,
    },
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
    ...overrides,
  };
}
beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'ru');
  getForm.mockResolvedValue(form());
});
async function editTitle() {
  const title = await screen.findByLabelText('Название');
  await userEvent.clear(title);
  await userEvent.type(title, 'Changed');
}
it('saves current content using the editing baseline', async () => {
  updateForm.mockResolvedValue(form({ revision: 4 }));
  renderRoutePage(RouteModule);
  await editTitle();
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
  await waitFor(() => {
    expect(updateForm).toHaveBeenCalledWith(
      'onboarding',
      expect.objectContaining({
        expected_revision: 3,
      }),
    );
  });
  expect(updateForm.mock.calls[0]?.[1]).toMatchObject({ schema: { title: 'Changed' } });
  expect(updateForm.mock.calls[0]?.[1]).not.toHaveProperty('version');
});
it('keeps edits and their token after a conflicting save until explicit reload', async () => {
  updateForm.mockRejectedValue(new ApiError(409, 'conflict'));
  getForm.mockResolvedValueOnce(form()).mockResolvedValue(form({ revision: 4 }));
  renderRoutePage(RouteModule);
  await editTitle();
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
  expect(await screen.findByRole('alert')).toBeInTheDocument();
  expect(screen.getByLabelText('Название')).toHaveValue('Changed');
  await waitFor(() => {
    expect(getForm).toHaveBeenCalledTimes(2);
  });
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
  await waitFor(() => {
    expect(updateForm).toHaveBeenCalledTimes(2);
  });
  expect(updateForm.mock.calls[1]?.[1]).toMatchObject({ expected_revision: 3 });
});
it('publishes the current form only after confirmation', async () => {
  publishForm.mockResolvedValue(form({ published: true, revision: 4 }));
  renderRoutePage(RouteModule);
  await screen.findByLabelText('Название');
  await userEvent.click(screen.getByRole('button', { name: 'Опубликовать' }));
  const dialog = await screen.findByRole('dialog');
  expect(publishForm).not.toHaveBeenCalled();
  await userEvent.type(within(dialog).getByLabelText(/Введите «опубликовать»/), 'опубликовать');
  await userEvent.click(within(dialog).getByRole('button', { name: 'Опубликовать' }));
  await waitFor(() => {
    expect(publishForm).toHaveBeenCalledWith('onboarding', { expected_revision: 3 });
  });
});
it('edits a published form directly and saves it as current content', async () => {
  getForm.mockResolvedValue(form({ published: true }));
  updateForm.mockResolvedValue(form({ revision: 4 }));
  renderRoutePage(RouteModule);
  await editTitle();
  await userEvent.click(screen.getByRole('button', { name: 'Сохранить' }));
  await waitFor(() => {
    expect(updateForm).toHaveBeenCalledOnce();
  });
  expect(screen.queryByRole('combobox', { name: 'Версии формы' })).toBeNull();
});
