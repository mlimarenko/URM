import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { renderPeople } from '@/test/people-render';
import { I18nProvider } from '@/i18n/I18nProvider';
import { DataTable, type DataColumn } from './data-table';

const sample = {
  id: 'one',
  name: 'Alex Example',
  source: 'LDAP',
  note: 'Optional detail',
  created: '2026-01-05T12:00:00Z',
  score: 10,
};
type Item = typeof sample;

const data: Item[] = [
  sample,
  {
    ...sample,
    id: 'two',
    name: 'Bella Second',
    source: 'AD',
    note: 'Second detail',
    created: '2026-02-10T12:00:00Z',
    score: 25,
  },
  {
    ...sample,
    id: 'three',
    name: 'Casey Third',
    source: 'LDAP',
    note: 'Third detail',
    created: '2026-03-15T12:00:00Z',
    score: 40,
  },
];

const columns: DataColumn<Item>[] = [
  {
    id: 'name',
    header: 'Имя',
    cell: (item) => item.name,
    getSortValue: (item) => item.name,
    getFilterValue: (item) => item.name,
    filter: { kind: 'text' },
  },
  {
    id: 'source',
    header: 'Источник',
    cell: (item) => item.source,
    getFilterValue: (item) => item.source,
    filter: { kind: 'select' },
  },
  {
    id: 'note',
    header: 'Примечание',
    cell: (item) => item.note,
    defaultHidden: true,
    getFilterValue: (item) => item.note,
    filter: { kind: 'text' },
  },
  {
    id: 'created',
    header: 'Дата',
    cell: (item) => item.created,
    getFilterValue: (item) => item.created,
    filter: { kind: 'date' },
  },
  {
    id: 'score',
    header: 'Баллы',
    cell: (item) => String(item.score),
    getFilterValue: (item) => item.score,
    filter: { kind: 'number' },
  },
];

function table(props: Partial<Parameters<typeof DataTable<Item>>[0]> = {}) {
  return renderPeople(
    <DataTable
      id="test.people"
      label="Люди"
      columns={columns}
      data={data}
      rowKey={(item) => item.id}
      {...props}
    />,
    { withSession: false },
  );
}

async function applyText(user: ReturnType<typeof userEvent.setup>, column: string, value: string) {
  await user.click(screen.getByRole('button', { name: `Фильтр: ${column}` }));
  const input = await screen.findByRole('textbox', { name: column });
  await user.clear(input);
  await user.type(input, value);
  await user.click(screen.getByRole('button', { name: 'Применить' }));
}

describe('shared data table', () => {
  it('selects only eligible visible rows, exposes a mixed state, and clears on filter changes', async () => {
    const user = userEvent.setup();
    const action = vi.fn();
    table({
      selection: {
        scope: 'people',
        eligible: (row) => row.id !== 'two',
        label: (row) => `Выбрать ${row.name}`,
        actions: (rows, clear) => (
          <button
            onClick={() => {
              action(rows.map((row) => row.id));
              clear();
            }}
          >
            Действие
          </button>
        ),
      },
    });
    const all = screen.getByRole('checkbox', { name: 'Выбрать все на странице' });
    expect(screen.getByRole('checkbox', { name: 'Выбрать Bella Second' })).toBeDisabled();
    await user.click(screen.getByRole('checkbox', { name: 'Выбрать Alex Example' }));
    expect(all).toHaveAttribute('aria-checked', 'mixed');
    await user.click(all);
    expect(all).toBeChecked();
    await user.click(screen.getByRole('button', { name: 'Действие' }));
    expect(action).toHaveBeenCalledWith(['one', 'three']);
    expect(screen.queryByRole('button', { name: 'Действие' })).not.toBeInTheDocument();
    await user.click(all);
    await applyText(user, 'Имя', 'Alex');
    expect(screen.queryByRole('button', { name: 'Действие' })).not.toBeInTheDocument();
    expect(screen.getByRole('checkbox', { name: 'Выбрать Alex Example' })).not.toBeChecked();
  });

  it('clears selection when the scope, page, or visible keys change', async () => {
    const user = userEvent.setup();
    const selection = {
      scope: 'first',
      eligible: () => true,
      label: (row: Item) => `Select ${row.name}`,
      actions: (rows: Item[]) => <button>{rows.map((row) => row.id).join(',')}</button>,
    };
    const props = {
      id: 'selection',
      label: 'People',
      columns,
      data,
      rowKey: (row: Item) => row.id,
    };
    const view = render(<DataTable {...props} selection={selection} />, { wrapper: I18nProvider });
    await user.click(screen.getByRole('checkbox', { name: 'Select Alex Example' }));
    view.rerender(<DataTable {...props} selection={{ ...selection, scope: 'second' }} />);
    expect(screen.queryByRole('button', { name: 'one' })).not.toBeInTheDocument();
    await user.click(screen.getByRole('checkbox', { name: 'Select Alex Example' }));
    view.rerender(
      <DataTable
        {...props}
        data={data.filter((row) => row.id !== 'two')}
        selection={{ ...selection, scope: 'second' }}
      />,
    );
    expect(screen.queryByRole('button', { name: 'one' })).not.toBeInTheDocument();
    const paging = { page: 1, pageSize: 2, total: 3, onPageChange: vi.fn() };
    view.rerender(<DataTable {...props} pagination={paging} selection={selection} />);
    await user.click(screen.getByRole('checkbox', { name: 'Select Alex Example' }));
    view.rerender(
      <DataTable {...props} pagination={{ ...paging, page: 2 }} selection={selection} />,
    );
    expect(screen.queryByRole('button', { name: 'one' })).not.toBeInTheDocument();
  });
  it('sorts the full local collection before paging and clears sorting via the keyboard', async () => {
    const user = userEvent.setup();
    table({
      data: Array.from({ length: 32 }, (_, index) => ({
        ...sample,
        id: String(index),
        name: `Person ${String(32 - index)}`,
      })),
    });
    await user.click(screen.getByRole('button', { name: 'Страница 2' }));
    const header = screen.getByRole('columnheader', { name: 'Имя' });
    const sort = within(header).getByRole('button', { name: 'Сортировать по колонке «Имя»' });
    sort.focus();

    await user.keyboard('{Enter}');
    expect(header).toHaveAttribute('aria-sort', 'ascending');
    const bodyRows = () => screen.getAllByRole('row').slice(1);
    expect(bodyRows()[0]).toHaveTextContent('Person 1');
    expect(bodyRows().at(-1)).toHaveTextContent('Person 25');
    expect(screen.getByRole('button', { name: 'Страница 1' })).toHaveAttribute(
      'aria-current',
      'page',
    );

    await user.keyboard('[Space]');
    expect(header).toHaveAttribute('aria-sort', 'descending');
    expect(bodyRows()[0]).toHaveTextContent('Person 32');

    await user.keyboard('{Enter}');
    expect(header).not.toHaveAttribute('aria-sort');
    expect(sort).toHaveFocus();
  });

  it('saves optional columns, keeps the identity visible, and resets the saved view', async () => {
    const user = userEvent.setup();
    const view = table({ data: [sample] });
    expect(screen.queryByRole('columnheader', { name: 'Примечание' })).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Колонки' }));
    expect(screen.getByRole('menuitemcheckbox', { name: 'Имя' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    await user.click(screen.getByRole('menuitemcheckbox', { name: 'Источник' }));
    await user.click(screen.getByRole('menuitemcheckbox', { name: 'Примечание' }));
    await user.keyboard('{Escape}');
    expect(screen.queryByRole('columnheader', { name: 'Источник' })).not.toBeInTheDocument();
    expect(screen.getByText('Optional detail')).toBeVisible();
    view.unmount();
    table({ data: [sample] });
    expect(screen.queryByRole('columnheader', { name: 'Источник' })).not.toBeInTheDocument();
    expect(screen.getByText('Optional detail')).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Колонки' }));
    await user.click(screen.getByRole('menuitem', { name: 'Сбросить вид' }));
    expect(screen.getByRole('columnheader', { name: 'Источник' })).toBeVisible();
    expect(screen.queryByRole('columnheader', { name: 'Примечание' })).not.toBeInTheDocument();
    expect(localStorage.getItem('urm.table.test.people')).toBeNull();
  });

  it('keeps the nonmodal columns menu over a usable table and restores gear focus', async () => {
    const user = userEvent.setup();
    table({ data: [sample] });
    const gear = screen.getByRole('button', { name: 'Колонки' });
    gear.focus();
    await user.keyboard('{Enter}');
    expect(await screen.findByRole('menuitemcheckbox', { name: 'Имя' })).toBeVisible();
    // Nonmodal: the page behind the menu is not aria-hidden.
    expect(screen.getByRole('cell', { name: 'Alex Example' })).toBeVisible();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(gear).toHaveFocus();
    });
    expect(screen.queryByRole('menuitemcheckbox', { name: 'Имя' })).not.toBeInTheDocument();
  });

  it('ignores damaged preferences and remains usable when persistence is unavailable', async () => {
    localStorage.setItem('urm.table.test.people', '{"hidden":');
    table();
    expect(screen.getByRole('cell', { name: 'Alex Example' })).toBeVisible();
    vi.spyOn(localStorage, 'setItem').mockImplementation(() => {
      throw new DOMException('Unavailable', 'SecurityError');
    });
    await userEvent.click(screen.getByRole('button', { name: 'Колонки' }));
    await userEvent.click(screen.getByRole('menuitemcheckbox', { name: 'Источник' }));
    expect(screen.queryByRole('columnheader', { name: 'Источник' })).not.toBeInTheDocument();
  });

  it('filters the full local collection from internal state and resets the page', async () => {
    const user = userEvent.setup();
    table({
      data: Array.from({ length: 55 }, (_, index) => ({
        ...sample,
        id: String(index),
        name: `Person ${String(index)}`,
      })),
    });
    await user.click(screen.getByRole('button', { name: 'Страница 3' }));
    expect(screen.getByText('51–55 из 55')).toBeVisible();

    await applyText(user, 'Имя', 'Person 5');
    expect(screen.getByText('1–6 из 6')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Страница 1' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    expect(screen.getByRole('cell', { name: 'Person 5' })).toBeVisible();
    expect(screen.queryByRole('cell', { name: 'Person 25' })).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Сбросить фильтры' }));
    expect(screen.getByText('1–25 из 55')).toBeVisible();
  });

  it('combines column filters and derives select facets from the other filters', async () => {
    const user = userEvent.setup();
    table();

    await user.click(screen.getByRole('button', { name: 'Фильтр: Источник' }));
    await user.click(await screen.findByRole('checkbox', { name: 'LDAP' }));
    await user.click(screen.getByRole('button', { name: 'Применить' }));
    expect(screen.getByText('Alex Example')).toBeVisible();
    expect(screen.getByText('Casey Third')).toBeVisible();
    expect(screen.queryByText('Bella Second')).not.toBeInTheDocument();
    const chips = screen.getByRole('group', { name: 'Фильтры' });
    expect(chips).toHaveTextContent('Источник');
    expect(chips).toHaveTextContent('LDAP');

    // Собственный фильтр не должен сужать список его же вариантов.
    await user.click(screen.getByRole('button', { name: 'Фильтр: Источник' }));
    expect(await screen.findByRole('checkbox', { name: 'AD' })).not.toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'LDAP' })).toBeChecked();
    await user.keyboard('{Escape}');

    await applyText(user, 'Имя', 'alex');
    expect(screen.getByText('Alex Example')).toBeVisible();
    expect(screen.queryByText('Casey Third')).not.toBeInTheDocument();
  });

  it('wraps long labels and lets the keyboard remove a selection outside the search', async () => {
    const user = userEvent.setup();
    const prefix = 'Группа РегиональноеУправлениеПроизводственнойАвтоматизации';
    const west = `${prefix} Запад`;
    const east = `${prefix} Восток`;
    const options = [
      { value: 'LDAP', label: west },
      { value: 'AD', label: east },
      ...Array.from({ length: 7 }, (_, index) => ({ value: String(index), label: `HQ ${index}` })),
    ];
    table({
      columns: columns.map((column): DataColumn<Item> =>
        column.id === 'source' ? { ...column, filter: { kind: 'select', options } } : column,
      ),
    });
    await applyText(user, 'Имя', 'l');
    const trigger = screen.getByRole('button', { name: 'Фильтр: Источник' });
    await user.click(trigger);
    const dialog = within(await screen.findByRole('dialog', { name: 'Фильтр: Источник' }));
    for (const name of [west, east]) {
      expect(dialog.getByRole('checkbox', { name })).not.toBeChecked();
      expect(dialog.getByText(name)).toHaveClass('whitespace-normal', '[overflow-wrap:anywhere]');
      expect(dialog.getByText(name)).not.toHaveClass('truncate');
    }
    await user.click(dialog.getByText(west));
    expect(dialog.getByRole('checkbox', { name: west })).toBeChecked();
    expect(dialog.getByRole('checkbox', { name: east })).not.toBeChecked();
    await user.click(dialog.getByRole('button', { name: 'Применить' }));
    expect(screen.getByText('Alex Example')).toBeVisible();
    expect(screen.queryByText('Bella Second')).not.toBeInTheDocument();

    trigger.focus();
    await user.keyboard('{Enter}');
    const search = await screen.findByRole('textbox');
    expect(search).toHaveFocus();
    await user.keyboard('восток');
    const selected = screen.getByRole('checkbox', { name: west });
    expect(selected).toBeChecked();
    expect(screen.getAllByRole('checkbox')).toHaveLength(2);
    await user.tab();
    expect(selected).toHaveFocus();
    await user.keyboard('[Space]');
    expect(search).toHaveFocus();
    expect(search).toHaveValue('восток');
    expect(screen.queryByRole('checkbox', { name: west })).not.toBeInTheDocument();
    expect(screen.getByRole('checkbox', { name: east })).not.toBeChecked();
    await user.keyboard('{Tab}{Tab}{Tab}');
    expect(screen.getByRole('button', { name: 'Применить' })).toHaveFocus();
    await user.keyboard('{Enter}');
    expect(trigger).toHaveAttribute('aria-pressed', 'false');
    expect(screen.getByText('Bella Second')).toBeVisible();
    expect(screen.queryByText('Casey Third')).not.toBeInTheDocument();
  });

  it('applies inclusive date and number ranges and clears a single column', async () => {
    const user = userEvent.setup();
    table();

    await user.click(screen.getByRole('button', { name: 'Фильтр: Дата' }));
    expect(screen.getByText('Даты по UTC')).toBeVisible();
    fireEvent.change(await screen.findByLabelText('От'), { target: { value: '2026-02-01' } });
    fireEvent.change(screen.getByLabelText('До'), { target: { value: '2026-02-28' } });
    await user.click(screen.getByRole('button', { name: 'Применить' }));
    expect(screen.getByText('Bella Second')).toBeVisible();
    expect(screen.queryByText('Alex Example')).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Убрать фильтр: Дата' }));
    await user.click(screen.getByRole('button', { name: 'Фильтр: Баллы' }));
    expect(screen.queryByText('Даты по UTC')).not.toBeInTheDocument();
    fireEvent.change(await screen.findByLabelText('От'), { target: { value: '30' } });
    await user.click(screen.getByRole('button', { name: 'Применить' }));
    expect(screen.getByText('Casey Third')).toBeVisible();
    expect(screen.queryByText('Bella Second')).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Фильтр: Баллы' }));
    await user.click(await screen.findByRole('button', { name: 'Очистить' }));
    expect(screen.getByText('Alex Example')).toBeVisible();
    expect(screen.queryByRole('group', { name: 'Фильтры' })).not.toBeInTheDocument();
  });

  it('rejects a reversed range with native bounds and keeps the popup open', async () => {
    const user = userEvent.setup();
    table();
    await user.click(screen.getByRole('button', { name: 'Фильтр: Дата' }));
    const from = await screen.findByLabelText('От');
    const to = screen.getByLabelText('До');
    fireEvent.change(from, { target: { value: '2026-03-01' } });
    fireEvent.change(to, { target: { value: '2026-02-01' } });
    expect(from).toHaveAttribute('max', '2026-02-01');
    expect(to).toHaveAttribute('min', '2026-03-01');

    await user.click(screen.getByRole('button', { name: 'Применить' }));
    expect(screen.getByLabelText('От')).toBeVisible();
    await user.keyboard('{Escape}');
    expect(screen.queryByRole('group', { name: 'Фильтры' })).not.toBeInTheDocument();
    expect(screen.getByRole('cell', { name: 'Alex Example' })).toBeVisible();

    await user.click(screen.getByRole('button', { name: 'Фильтр: Дата' }));
    fireEvent.change(await screen.findByLabelText('От'), { target: { value: '2026-01-01' } });
    fireEvent.change(screen.getByLabelText('До'), { target: { value: '2026-02-28' } });
    await user.click(screen.getByRole('button', { name: 'Применить' }));
    expect(screen.queryByLabelText('От')).not.toBeInTheDocument();
    expect(screen.getByText('Bella Second')).toBeVisible();
  });

  it('keeps a column with an active filter visible and locked in the column menu', async () => {
    const user = userEvent.setup();
    table({ columnFilters: { note: { text: 'detail' } }, onColumnFiltersChange: vi.fn() });
    expect(screen.getByRole('columnheader', { name: 'Примечание' })).toBeVisible();
    expect(screen.getByRole('group', { name: 'Фильтры' })).toHaveTextContent('detail');
    await user.click(screen.getByRole('button', { name: 'Колонки' }));
    const item = screen.getByRole('menuitemcheckbox', { name: 'Примечание' });
    expect(item).toHaveAttribute('aria-disabled', 'true');
    expect(item).toBeChecked();
    expect(screen.getByText('Колонка с активным фильтром остаётся видимой.')).toBeVisible();
  });

  it('delegates filters on a server page without filtering it or faking its total', async () => {
    const user = userEvent.setup();
    const onColumnFiltersChange = vi.fn();
    table({
      pagination: { page: 1, pageSize: 25, total: 100, onPageChange: vi.fn() },
      columnFilters: {},
      onColumnFiltersChange,
    });
    // Фасет по загруженной странице соврал бы о полном наборе.
    expect(screen.queryByRole('button', { name: 'Фильтр: Источник' })).not.toBeInTheDocument();
    expect(
      screen.queryByRole('button', { name: 'Сортировать по колонке «Имя»' }),
    ).not.toBeInTheDocument();

    await applyText(user, 'Имя', 'zzz');
    expect(onColumnFiltersChange).toHaveBeenCalledTimes(1);
    expect(onColumnFiltersChange.mock.calls[0]?.[0]).toEqual({ name: { text: 'zzz' } });
    expect(screen.getByText('Alex Example')).toBeVisible();
    expect(screen.getByText('1–25 из 100')).toBeVisible();
  });

  it('offers a metadata-only filter on a server page and delegates the value unchanged', async () => {
    const user = userEvent.setup();
    const onColumnFiltersChange = vi.fn();
    table({
      // Сервер сопоставляет сам: аксессор для удалённой колонки не требуется.
      columns: [
        { id: 'name', header: 'Имя', cell: (item) => item.name, filter: { kind: 'text' } },
        { id: 'source', header: 'Источник', cell: (item) => item.source },
      ],
      pagination: { page: 1, pageSize: 25, total: 100, onPageChange: vi.fn() },
      columnFilters: {},
      onColumnFiltersChange,
    });

    await applyText(user, 'Имя', 'zzz');
    expect(onColumnFiltersChange).toHaveBeenCalledTimes(1);
    expect(onColumnFiltersChange.mock.calls[0]?.[0]).toEqual({ name: { text: 'zzz' } });
    expect(screen.getByText('Alex Example')).toBeVisible();
    expect(screen.getByText('1–25 из 100')).toBeVisible();
  });

  it('shows no filter controls for an external page without callbacks', () => {
    table({ pagination: { page: 1, pageSize: 25, total: 100, onPageChange: vi.fn() } });
    expect(screen.queryByRole('button', { name: 'Фильтр: Имя' })).not.toBeInTheDocument();
    expect(screen.queryByRole('group', { name: 'Фильтры' })).not.toBeInTheDocument();
    expect(screen.getByText('Alex Example')).toBeVisible();
  });

  it('filters a full array without a footer when pagination is off', async () => {
    const user = userEvent.setup();
    table({ pagination: false });
    await applyText(user, 'Имя', 'alex');
    expect(screen.getByText('Alex Example')).toBeVisible();
    expect(screen.queryByText('Casey Third')).not.toBeInTheDocument();
    expect(screen.queryByRole('navigation', { name: 'Страницы списка' })).not.toBeInTheDocument();
  });

  it('keeps single-row surfaces without filter or column controls', () => {
    table({ data: [sample], pagination: false, showControls: false });
    expect(screen.getByText('Alex Example')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Фильтр: Имя' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Колонки' })).not.toBeInTheDocument();
  });

  it('paginates a loaded collection and resets the page when its size changes', async () => {
    table({
      data: Array.from({ length: 55 }, (_, index) => ({
        ...sample,
        id: String(index),
        name: `Person ${String(index)}`,
      })),
    });
    expect(screen.getByText('1–25 из 55')).toBeVisible();
    expect(screen.queryByText('Person 25')).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Страница 3' }));
    expect(screen.getByText('51–55 из 55')).toBeVisible();
    await userEvent.click(screen.getByRole('combobox', { name: 'На странице:' }));
    await userEvent.click(screen.getByRole('option', { name: '50' }));
    expect(screen.getByText('1–50 из 55')).toBeVisible();
    expect(screen.getByText('Person 49')).toBeVisible();
  });

  it('does not slice a server page a second time and delegates page and size changes', async () => {
    const onPageChange = vi.fn();
    const onPageSizeChange = vi.fn();
    table({ pagination: { page: 2, pageSize: 25, total: 100, onPageChange, onPageSizeChange } });
    expect(screen.getByRole('cell', { name: 'Alex Example' })).toBeVisible();
    expect(screen.getByText('26–50 из 100')).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Назад' }));
    expect(onPageChange).toHaveBeenCalledWith(1);
    await userEvent.click(screen.getByRole('combobox', { name: 'На странице:' }));
    await userEvent.click(screen.getByRole('option', { name: '100' }));
    expect(onPageSizeChange).toHaveBeenCalledWith(100);
  });

  it('opens a named dialog filter from the keyboard and restores focus on Escape', async () => {
    const user = userEvent.setup();
    const hint = 'По видимому имени';
    table({
      columns: columns.map((column): DataColumn<Item> =>
        column.id === 'name' ? { ...column, filter: { kind: 'text', hint } } : column,
      ),
    });
    const trigger = screen.getByRole('button', { name: 'Фильтр: Имя' });
    expect(trigger).toHaveAttribute('aria-haspopup', 'dialog');
    trigger.focus();
    await user.keyboard('{Enter}');
    const dialog = await screen.findByRole('dialog', { name: 'Фильтр: Имя' });
    expect(dialog).toBeVisible();
    expect(dialog).toHaveAccessibleDescription(hint);
    expect(within(dialog).getByText(hint)).toBeVisible();
    const input = await screen.findByRole('textbox', { name: 'Имя' });
    expect(input).toHaveFocus();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(trigger).toHaveFocus();
    });
    expect(screen.queryByRole('dialog', { name: 'Фильтр: Имя' })).not.toBeInTheDocument();
  });

  it('keeps expanded details lazy and keyboard reachable', async () => {
    const details = vi.fn((item: Item) => <p>{item.note}</p>);
    table({ renderDetails: details, rowLabel: (item) => item.name });
    expect(details).not.toHaveBeenCalled();
    const toggle = screen.getByRole('button', { name: 'Подробности: Alex Example' });
    toggle.focus();
    await userEvent.keyboard('{Enter}');
    const region = document.getElementById(toggle.getAttribute('aria-controls') ?? '');
    if (!region) throw new Error('Expanded details must be associated with their toggle');
    expect(within(region).getByText('Optional detail')).toBeVisible();
    await userEvent.keyboard('{Enter}');
    expect(screen.queryByText('Optional detail')).not.toBeInTheDocument();
  });
});

describe('column widths', () => {
  it('uses the rendered natural width as the starting point for each keyboard step', async () => {
    const user = userEvent.setup();
    table();
    const header = screen.getByRole('columnheader', { name: 'Источник' });
    let renderedWidth = 329;
    vi.spyOn(header, 'getBoundingClientRect').mockImplementation(
      () =>
        ({
          width: renderedWidth,
        }) as DOMRect,
    );
    const resize = within(header).getByRole('separator');
    resize.focus();
    await user.keyboard('{ArrowLeft}');
    expect(JSON.parse(localStorage.getItem('urm.table.widths.test.people') ?? '{}')).toEqual({
      source: 319,
    });
    renderedWidth = 319;
    await user.keyboard('{ArrowLeft}');
    expect(JSON.parse(localStorage.getItem('urm.table.widths.test.people') ?? '{}')).toEqual({
      source: 309,
    });
  });

  it('resizes with keyboard, persists independently, and resets the view', async () => {
    const user = userEvent.setup();
    const view = table();
    const resize = screen.getByRole('separator', { name: 'Ширина колонки: Имя' });
    resize.focus();
    await user.keyboard('{ArrowRight}{ArrowRight}');
    expect(JSON.parse(localStorage.getItem('urm.table.widths.test.people') ?? '{}')).toEqual({
      name: 240,
    });
    view.unmount();
    table();
    expect(screen.getByRole('separator', { name: 'Ширина колонки: Имя' })).toHaveAttribute(
      'aria-valuenow',
      '240',
    );
    expect(screen.getByRole('separator', { name: 'Ширина колонки: Источник' })).toHaveAttribute(
      'aria-valuenow',
      '220',
    );
    await user.click(screen.getByRole('button', { name: 'Колонки' }));
    await user.click(screen.getByRole('menuitem', { name: 'Сбросить вид' }));
    expect(localStorage.getItem('urm.table.widths.test.people')).toBeNull();
  });
});
