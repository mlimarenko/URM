import { renderWithProviders } from '@/test/render';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  applyConsentIdentity,
  CONSENT_STORAGE_KEY,
  readConsent,
  resetConsentStore,
} from '@/telemetry/consent';
import { ConsentPrompt } from './consent-prompt';

const PREFERENCE_ENDPOINT = '/api/me/preferences/telemetry-consent';

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

function requestUrl(input: RequestInfo | URL): string {
  if (typeof input === 'string') return input;
  return input instanceof URL ? input.href : input.url;
}

function preferenceFetch(handler: (method: string) => Response | Promise<Response>) {
  return vi.fn((input: RequestInfo | URL, init?: RequestInit) =>
    Promise.resolve(
      requestUrl(input) === PREFERENCE_ENDPOINT
        ? handler(init?.method ?? 'GET')
        : new Response(null, { status: 202 }),
    ),
  );
}

beforeEach(() => {
  resetConsentStore();
  window.localStorage.clear();
  window.localStorage.setItem('urm.language', 'ru');
});

describe('consent prompt', () => {
  it('stays hidden while the choice is loading', () => {
    renderWithProviders(<ConsentPrompt />);
    expect(screen.queryByRole('region')).toBeNull();
  });

  it('appears only when the choice is ready and unknown', async () => {
    applyConsentIdentity({ kind: 'anonymous' });
    renderWithProviders(<ConsentPrompt />);
    expect(await screen.findByRole('region')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Разрешить' })).toBeEnabled();
  });

  it('hides after a decision', async () => {
    applyConsentIdentity({ kind: 'anonymous' });
    renderWithProviders(<ConsentPrompt />);
    await userEvent.click(await screen.findByRole('button', { name: 'Отклонить' }));
    expect(screen.queryByRole('region')).toBeNull();
    expect(window.localStorage.getItem(CONSENT_STORAGE_KEY)).toBe('denied');
  });

  it('disables both buttons while an account write is in flight', async () => {
    let resolvePut: ((response: Response) => void) | undefined;
    const put = new Promise<Response>((resolve) => {
      resolvePut = resolve;
    });
    vi.stubGlobal(
      'fetch',
      preferenceFetch((method) => (method === 'GET' ? jsonResponse({ consent: null }) : put)),
    );
    applyConsentIdentity({ kind: 'account', subject: 'alice' });
    renderWithProviders(<ConsentPrompt />);

    const accept = await screen.findByRole('button', { name: 'Разрешить' });
    await userEvent.click(accept);
    expect(accept).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Отклонить' })).toBeDisabled();
    resolvePut?.(jsonResponse({ consent: 'granted' }));
    await waitFor(() => {
      expect(readConsent()).toBe('granted');
    });
    expect(screen.queryByRole('region')).toBeNull();
  });

  it('shows an inline error and a retry when hydration fails', async () => {
    const fetch = preferenceFetch(() => jsonResponse({}, 500));
    vi.stubGlobal('fetch', fetch);
    applyConsentIdentity({ kind: 'account', subject: 'alice' });
    renderWithProviders(<ConsentPrompt />);

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Не удалось получить сохранённый выбор. Повторите попытку.',
    );
    expect(screen.getByRole('button', { name: 'Разрешить' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Отклонить' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Повторить' }));
    expect(fetch.mock.calls.length).toBeGreaterThan(1);
  });
});
