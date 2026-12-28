import { expect, it, vi } from 'vitest';
import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithProviders } from '@/test/render';
import type { PrincipalLoader } from '@/hooks/use-principal-names';
import { PrincipalPicker, type PrincipalPickerLabels } from './principal-picker';

const labels: PrincipalPickerLabels = {
  label: 'Recipients',
  search: 'Search',
  selected: 'Selected',
  empty: 'No matches',
  unavailable: 'Unavailable',
  shown: (shown, total) => `${String(shown)} / ${String(total)}`,
  remove: (name) => `Remove ${name}`,
};
const items = [
  { id: 'a', display_name: 'Alice' },
  { id: 'b', display_name: 'Bob' },
];

it('never submits the form or adds an old result while the search changes', async () => {
  const user = userEvent.setup();
  const change = vi.fn();
  const submit = vi.fn();
  const load: PrincipalLoader = ({ search }) =>
    Promise.resolve(search ? { items: [], total: 0 } : { items, total: 12 });
  renderWithProviders(
    <form
      onSubmit={(event) => {
        event.preventDefault();
        submit();
      }}
    >
      <PrincipalPicker
        value={[]}
        onChange={change}
        load={load}
        namespace="people"
        labels={labels}
      />
      <button type="submit">Save</button>
    </form>,
  );
  const input = screen.getByRole('combobox', { name: labels.label });
  const list = await screen.findByRole('listbox', { name: labels.label });
  expect(input).toHaveAttribute('aria-controls', list.id);
  expect(screen.getByText('2 / 12')).toBeVisible();
  await user.click(input);
  await user.keyboard('{ArrowDown}{ArrowDown}{Enter}');
  expect(change).toHaveBeenCalledWith(['b']);
  expect(input).toHaveFocus();
  await user.keyboard('{ArrowUp}x{Enter}');
  expect(input).not.toHaveAttribute('aria-activedescendant');
  expect(screen.queryByRole('option')).toBeNull();
  expect(await screen.findByText(labels.empty)).toBeVisible();
  await user.keyboard('{Enter}');
  expect(change).toHaveBeenCalledTimes(1);
  expect(submit).not.toHaveBeenCalled();
});

it('counts only visible options and stops counting at the selection limit', async () => {
  const load: PrincipalLoader = () => Promise.resolve({ items, total: 12 });
  const props = { value: ['a'], onChange: vi.fn(), load, namespace: 'people', labels };
  const view = renderWithProviders(<PrincipalPicker {...props} />);
  expect(await screen.findByText('1 / 12')).toBeVisible();
  view.unmount();
  renderWithProviders(<PrincipalPicker {...props} multiple={false} />);
  expect(await screen.findByText(/Достигнут лимит выбора/)).toBeVisible();
  expect(screen.queryByRole('option')).toBeNull();
  expect(screen.queryByText(/\/ 12/)).toBeNull();
});

it('associates the search failure with the field and restores focus on explicit retry', async () => {
  const user = userEvent.setup();
  const load = vi
    .fn<PrincipalLoader>()
    .mockRejectedValueOnce(new Error('failed'))
    .mockResolvedValue({ items, total: items.length });
  renderWithProviders(
    <PrincipalPicker
      value={[]}
      onChange={vi.fn()}
      load={load}
      namespace="people"
      labels={labels}
    />,
  );
  const input = screen.getByRole('combobox', { name: labels.label });
  const alert = await screen.findByRole('alert');
  expect(document.getElementById(input.getAttribute('aria-describedby') ?? '')).toContainElement(
    alert,
  );
  await user.click(within(alert).getByRole('button'));
  expect(await screen.findByRole('option', { name: 'Alice' })).toBeVisible();
  expect(screen.queryByRole('alert')).toBeNull();
  expect(input).toHaveFocus();
});
