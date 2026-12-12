import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { renderPeople } from '@/test/people-render';
import { ListPagination } from './list-controls';

describe('list controls', () => {
  it('keeps previous and next with disabled boundaries and no first/last jumps', async () => {
    const onChange = vi.fn();
    renderPeople(<ListPagination page={1} totalPages={2} onChange={onChange} />, {
      withSession: false,
    });
    expect(screen.getByRole('button', { name: 'Назад' })).toBeDisabled();
    expect(screen.queryByRole('button', { name: 'Первая страница' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Последняя страница' })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Вперёд' }));
    expect(onChange).toHaveBeenCalledWith(2);
    expect(screen.getByRole('navigation', { name: 'Страницы списка' })).toHaveTextContent('1 из 2');
  });

  it('renders the total and per-page on the left and a numbered window on the right', async () => {
    const onChange = vi.fn();
    const onPageSizeChange = vi.fn();
    renderPeople(
      <ListPagination
        page={5}
        totalPages={10}
        total={950}
        pageSize={25}
        onPageSizeChange={onPageSizeChange}
        onChange={onChange}
      />,
      { withSession: false },
    );

    expect(screen.getByText('101–125 из 950')).toBeInTheDocument();

    const page5 = screen.getByRole('button', { name: 'Страница 5' });
    expect(page5).toHaveAttribute('aria-current', 'page');
    expect(screen.getByRole('button', { name: 'Страница 1' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Страница 4' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Страница 6' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Страница 10' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Страница 2' })).not.toBeInTheDocument();

    await userEvent.click(screen.getByRole('button', { name: 'Страница 6' }));
    expect(onChange).toHaveBeenCalledWith(6);

    await userEvent.click(screen.getByRole('combobox', { name: 'На странице:' }));
    await userEvent.click(screen.getByRole('option', { name: '100' }));
    expect(onPageSizeChange).toHaveBeenCalledWith(100);
  });
});
