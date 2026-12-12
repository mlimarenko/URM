import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { Route } from '@/routes/__root';

vi.mock('@tanstack/react-router', async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  useRouter: () => ({ invalidate: vi.fn() }),
}));

describe('root error fallback', () => {
  it('renders localized recovery outside the failed root provider tree', () => {
    document.documentElement.lang = 'ru';
    const Fallback = Route.options.errorComponent;
    if (!Fallback) throw new Error('Root error fallback is required');
    render(<Fallback error={new Error('private backend detail')} reset={vi.fn()} />);
    expect(screen.getByRole('button', { name: 'Повторить' })).toBeInTheDocument();
    expect(screen.queryByText('private backend detail')).toBeNull();
  });
});
