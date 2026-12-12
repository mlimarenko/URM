import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it, vi } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { GraphSearch } from './graph-search';

it('finds a block by its readable name and selects its unchanged execution id', async () => {
  const select = vi.fn();
  render(
    <I18nProvider>
      <GraphSearch
        open
        nodes={[
          { id: 'opaque', type: 'action', name: 'Создать учётную запись' },
          { id: 'mail', type: 'action', name: 'Создать почту' },
        ]}
        onSelect={select}
        onClose={vi.fn()}
      />
    </I18nProvider>,
  );
  await userEvent.type(screen.getByTestId('graph-search-input'), 'учётную');
  expect(screen.getByTestId('graph-search-result-opaque')).toHaveTextContent(
    'Создать учётную запись',
  );
  expect(screen.queryByTestId('graph-search-result-mail')).not.toBeInTheDocument();
  await userEvent.keyboard('{Enter}');
  expect(select).toHaveBeenCalledWith('opaque');
});
