import { render, screen } from '@testing-library/react';
import type { UseQueryResult } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { ApiError } from '@/api';
import { ErrorState, QueryBoundary } from './states';

interface Items {
  items: string[];
}

function result(
  data: Items | undefined,
  error: Error | null,
  pending: boolean,
): UseQueryResult<Items> {
  return { data, error, isPending: pending, refetch: vi.fn() } as unknown as UseQueryResult<Items>;
}

describe('resource boundary', () => {
  it('renders only the state that actually exists, never raw server errors', () => {
    const view = (query: UseQueryResult<Items>) => (
      <I18nProvider>
        <QueryBoundary query={query} rows={2}>
          {(data) => <p>{data.items.join(', ')}</p>}
        </QueryBoundary>
      </I18nProvider>
    );
    const { rerender, container } = render(view(result(undefined, null, true)));
    expect(container.querySelector('[aria-busy="true"]')).not.toBeNull();
    expect(screen.queryByText('ready')).not.toBeInTheDocument();
    rerender(view(result(undefined, new Error('internal detail'), false)));
    expect(screen.getByRole('alert')).toHaveTextContent('Не удалось загрузить данные');
    expect(screen.queryByText('internal detail')).not.toBeInTheDocument();
    rerender(view(result({ items: ['ready'] }, null, false)));
    expect(screen.getByText('ready')).toBeInTheDocument();
  });

  it('shows the server trace id on failure and nothing when absent', () => {
    const { rerender } = render(
      <I18nProvider>
        <ErrorState error={new ApiError(503, 'server failed', undefined, 'a'.repeat(32))} />
      </I18nProvider>,
    );
    expect(screen.getByRole('alert')).toHaveTextContent(`Код трассы: ${'a'.repeat(32)}`);
    rerender(
      <I18nProvider>
        <ErrorState error={new Error('offline')} />
      </I18nProvider>,
    );
    expect(screen.getByRole('alert')).not.toHaveTextContent('Код трассы');
  });
});
