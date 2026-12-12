import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { Disclosure, KeyValues, PanelHeader, Pill } from './primitives';

describe('readable panel text', () => {
  it('wraps long panel headings and status text instead of clipping them', () => {
    render(
      <PanelHeader title="ДлинноеНазваниеПанели" actions={<Pill>НесохранённыеПравки</Pill>} />,
    );
    expect(screen.getByRole('heading')).not.toHaveClass('truncate');
    expect(screen.getByRole('heading')).toHaveClass('[overflow-wrap:anywhere]');
    expect(screen.getByText('НесохранённыеПравки')).not.toHaveClass('truncate');
    expect(screen.getByText('НесохранённыеПравки')).toHaveClass('[overflow-wrap:anywhere]');
  });

  it('keeps secondary content mounted and gives its disclosure a visible keyboard focus', () => {
    render(
      <Disclosure title="ДлинноеНазваниеДополнительногоРаздела">
        <input aria-label="Черновик" defaultValue="Сохранённый текст" />
      </Disclosure>,
    );
    const summary = screen.getByText('ДлинноеНазваниеДополнительногоРаздела');
    expect(summary).toHaveClass('focus-visible:outline-2', '[overflow-wrap:anywhere]');
    expect(summary.closest('details')).not.toHaveAttribute('open');
    expect(screen.getByRole('textbox', { hidden: true })).toHaveValue('Сохранённый текст');
  });

  it('allows complete technical parameter names and values to wrap', () => {
    render(<KeyValues value={{ ДлинноеИмяПараметра: 'ДлинноеЗначениеПараметра' }} />);
    for (const label of ['ДлинноеИмяПараметра', 'ДлинноеЗначениеПараметра']) {
      expect(screen.getByText(label)).toHaveClass('[overflow-wrap:anywhere]');
      expect(screen.getByText(label)).not.toHaveClass('truncate');
    }
  });
});
