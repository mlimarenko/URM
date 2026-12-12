import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { I18nProvider } from '@/i18n/I18nProvider';
import { CanvasToolbar } from './canvas-toolbar';

const noop = vi.fn();

function renderToolbar(props: Partial<Parameters<typeof CanvasToolbar>[0]> = {}) {
  return render(
    <I18nProvider>
      <CanvasToolbar
        zoom={1}
        canUndo={false}
        canRedo={false}
        minimap
        onZoomIn={noop}
        onZoomOut={noop}
        onFit={noop}
        onAutoLayout={noop}
        onUndo={noop}
        onRedo={noop}
        onToggleMinimap={noop}
        {...props}
      />
    </I18nProvider>,
  );
}

describe('CanvasToolbar', () => {
  it('shows the zoom percentage and disables history when empty', () => {
    renderToolbar({ zoom: 1.25 });
    expect(screen.getByText('125%')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Отменить' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Вернуть' })).toBeDisabled();
  });

  it('keeps secondary tools in a menu and enables history from props', async () => {
    const onUndo = vi.fn();
    renderToolbar({ canUndo: true, canRedo: true, onUndo });
    const undo = screen.getByRole('button', { name: 'Отменить' });
    expect(undo).toBeEnabled();
    fireEvent.click(undo);
    expect(onUndo).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('menuitem', { name: 'Упорядочить' })).not.toBeInTheDocument();
    const trigger = screen.getByRole('button', { name: 'Инструменты' });
    await userEvent.click(trigger);
    expect(screen.getByRole('menuitem', { name: 'Упорядочить' })).not.toHaveAttribute(
      'data-disabled',
    );
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('menuitem', { name: 'Упорядочить' })).not.toBeInTheDocument();
    expect(trigger).toHaveFocus();
  });

  it('removes editing controls in read-only mode while allowing navigation', async () => {
    renderToolbar({
      readOnly: true,
      canUndo: true,
      canRedo: true,
      onOpenPalette: noop,
      onSave: noop,
    });
    expect(screen.queryByRole('button', { name: 'Отменить' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Вернуть' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Каталог блоков' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Сохранить · черновик' })).not.toBeInTheDocument();
    expect(screen.getByText('Только чтение')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Инструменты' }));
    expect(screen.queryByRole('menuitem', { name: 'Упорядочить' })).not.toBeInTheDocument();
    expect(screen.getByRole('menuitem', { name: 'Скрыть карту' })).not.toHaveAttribute(
      'data-disabled',
    );
  });
});
