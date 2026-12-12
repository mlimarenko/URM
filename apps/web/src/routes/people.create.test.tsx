import { beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { createRouterMock } from '@/test/mocks';
import { renderPeople } from '@/test/people-render';
import { APPROVAL_SOURCE, PENDING_REQUEST } from '@/test/people-fixtures';

vi.mock('sonner', async () => (await import('@/test/test-doubles')).sonner);

vi.mock('@/api', async (importOriginal) =>
  (await import('@/test/mocks')).apiMockFor('people-create')(importOriginal),
);

vi.mock('@tanstack/react-router', () => createRouterMock({ pathname: '/people' }));

import { api } from '@/api';
import { CreatePersonDialog } from './people';

function renderDialog() {
  return renderPeople(
    <CreatePersonDialog
      sources={[APPROVAL_SOURCE]}
      sourcesError={null}
      sourcesPending={false}
      sourcesAllowed
      onRetrySources={vi.fn()}
      open
      onOpenChange={vi.fn()}
    />,
    { withSession: false },
  );
}

async function fillForm() {
  await userEvent.type(screen.getByLabelText('Имя'), 'Иван');
  await userEvent.type(screen.getByLabelText('Фамилия'), 'Петров');
  await userEvent.type(screen.getByLabelText('Логин'), 'i.petrov');
  await userEvent.type(screen.getByLabelText('Почта'), 'i.petrov@romashka.local');
}

describe('create person dialog', () => {
  beforeEach(() => {
    localStorage.setItem('urm.language', 'ru');
    vi.mocked(api.createPerson).mockResolvedValue({
      id: PENDING_REQUEST.id,
      source_name: APPROVAL_SOURCE.name,
      login: 'i.petrov',
      state: 'pending_approval',
      person_id: null,
      error: null,
      created_at: '2026-02-01T10:00:00Z',
    });
    vi.mocked(api.getPersonRequest).mockResolvedValue(PENDING_REQUEST);
  });

  it('shows the awaiting-approval message linking to the requests view and stops polling', async () => {
    renderDialog();
    expect(screen.queryByText(/directory[.]ldap/)).toBeNull();
    await fillForm();
    await userEvent.click(screen.getByRole('button', { name: 'Создать' }));

    expect(await screen.findByText('Заявка ждёт согласования')).toBeInTheDocument();
    expect(screen.getByText(/Учётная запись появится после одобрения заявки/)).toBeVisible();
    const link = screen.getByRole('link', { name: 'Открыть заявки' });
    expect(link).toHaveAttribute('data-search', JSON.stringify({ view: 'requests' }));

    // Ответ awaiting-approval не запускает опрос: источника не касаемся.
    await waitFor(() => {
      expect(api.createPerson).toHaveBeenCalledTimes(1);
    });
    expect(api.getPersonRequest).not.toHaveBeenCalled();
  });
});
