import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { EnumSelect } from './enum-select';

describe('schema enum literals', () => {
  it('recomputes the positional Radix value when choices are reordered', async () => {
    const onChange = vi.fn();
    const choice = (options: string[]) => (
      <I18nProvider>
        <EnumSelect
          options={options}
          value="beta"
          onChange={onChange}
          label="Choice"
          placeholder="Choose"
        />
      </I18nProvider>
    );
    const { rerender } = render(choice(['alpha', 'beta']));
    rerender(choice(['beta', 'alpha']));
    expect(screen.getByRole('combobox', { name: 'Choice' })).toHaveTextContent('beta');
    await userEvent.click(screen.getByRole('combobox', { name: 'Choice' }));
    await userEvent.click(screen.getByRole('option', { name: 'alpha' }));
    expect(onChange).toHaveBeenCalledWith('alpha');
  });

  it.each([
    { literal: ' alpha ', label: 'alpha', value: undefined },
    { literal: '', label: 'Пустая строка', value: 'beta' },
    { literal: ' ', label: '" "', value: 'beta' },
  ])(
    'returns the exact schema literal $literal, not the Radix index or placeholder',
    async ({ literal, label, value }) => {
      const onChange = vi.fn();
      render(
        <I18nProvider>
          <EnumSelect
            options={[literal, 'beta']}
            value={value}
            onChange={onChange}
            label="Choice"
            placeholder="Choose"
          />
        </I18nProvider>,
      );
      await userEvent.click(screen.getByRole('combobox', { name: 'Choice' }));
      await userEvent.click(screen.getByRole('option', { name: label }));
      expect(onChange).toHaveBeenCalledWith(literal);
    },
  );
});
