import { renderWithProviders } from '@/test/render';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  applyConsentIdentity,
  CONSENT_STORAGE_KEY,
  resetConsentStore,
  type ConsentIdentity,
} from '@/telemetry/consent';
import { TelemetrySettings } from './telemetry-settings';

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

function preferenceFetch(
  handler: (method: string, init?: RequestInit) => Response | Promise<Response>,
) {
  return vi.fn((input: RequestInfo | URL, init?: RequestInit) =>
    Promise.resolve(
      requestUrl(input) === PREFERENCE_ENDPOINT
        ? handler(init?.method ?? 'GET', init)
        : new Response(null, { status: 202 }),
    ),
  );
}

function renderSettings(identity: ConsentIdentity) {
  applyConsentIdentity(identity);
  return renderWithProviders(<TelemetrySettings />);
}

beforeEach(() => {
  resetConsentStore();
  window.localStorage.clear();
  window.localStorage.setItem('urm.language', 'ru');
});

describe('telemetry settings', () => {
  it('shows a loading state instead of a toggle', () => {
    renderWithProviders(<TelemetrySettings />);
    expect(screen.getByText('Загружаем сохранённый выбор…')).toBeInTheDocument();
    expect(screen.queryByRole('checkbox')).toBeNull();
  });

  it('hydrates the account value and describes the account scope', async () => {
    vi.stubGlobal(
      'fetch',
      preferenceFetch(() => jsonResponse({ consent: 'denied' })),
    );
    renderSettings({ kind: 'account', subject: 'alice' });

    const checkbox = await screen.findByRole('checkbox', { name: 'Отправлять телеметрию' });
    expect(checkbox).not.toBeChecked();
    expect(checkbox).toBeEnabled();
    expect(
      screen.getByText('Выбор хранится в аккаунте и действует на всех устройствах после входа.'),
    ).toBeInTheDocument();
  });

  it('persists a grant before showing it as checked', async () => {
    let resolvePut: ((response: Response) => void) | undefined;
    const put = new Promise<Response>((resolve) => {
      resolvePut = resolve;
    });
    const fetch = preferenceFetch((method) =>
      method === 'GET' ? jsonResponse({ consent: null }) : put,
    );
    vi.stubGlobal('fetch', fetch);
    renderSettings({ kind: 'account', subject: 'alice' });

    const checkbox = await screen.findByRole('checkbox', { name: 'Отправлять телеметрию' });
    await userEvent.click(checkbox);
    expect(checkbox).toBeDisabled();
    expect(checkbox).not.toBeChecked();
    expect(fetch.mock.calls.some((call) => call[1]?.method === 'PUT')).toBe(true);

    resolvePut?.(jsonResponse({ consent: 'granted' }));
    await waitFor(() => {
      expect(checkbox).toBeChecked();
    });
  });

  it('reports a save failure and retries the same decision', async () => {
    let failSave = true;
    const fetch = preferenceFetch((method) => {
      if (method === 'GET') return jsonResponse({ consent: 'granted' });
      if (failSave) {
        failSave = false;
        return jsonResponse({}, 500);
      }
      return jsonResponse({ consent: 'denied' });
    });
    vi.stubGlobal('fetch', fetch);
    renderSettings({ kind: 'account', subject: 'alice' });

    const checkbox = await screen.findByRole('checkbox', { name: 'Отправлять телеметрию' });
    await waitFor(() => {
      expect(checkbox).toBeChecked();
    });
    await userEvent.click(checkbox);

    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Не удалось сохранить выбор телеметрии.',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Повторить' }));
    await waitFor(() => {
      expect(screen.queryByRole('alert')).toBeNull();
    });
    expect(checkbox).not.toBeChecked();
  });

  it('uses the browser scope for an anonymous visitor', async () => {
    window.localStorage.setItem(CONSENT_STORAGE_KEY, 'granted');
    renderSettings({ kind: 'anonymous' });

    const checkbox = await screen.findByRole('checkbox', { name: 'Отправлять телеметрию' });
    expect(checkbox).toBeChecked();
    expect(
      screen.getByText('Выбор хранится только в этом браузере, пока вы не вошли.'),
    ).toBeInTheDocument();
  });
});
