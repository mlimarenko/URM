import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import { focusManager } from '@tanstack/react-query';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { useState } from 'react';
import { api, ApiError, type GrantNoticeDeliveryPage } from '@/api';
import { MANAGED_GRANT, NOTICE_POLICY } from '@/test/access-fixtures';
import { renderPeople } from '@/test/people-render';
import * as formatting from '@/lib/format';
import { useLanguage } from '@/i18n/context';
import { GrantNoticeDeliveries } from './grant-notice-deliveries';

afterEach(() => {
  vi.restoreAllMocks();
});

const CURRENT: GrantNoticeDeliveryPage['items'][number] = {
  id: 'delivery-0',
  window_id: 'current-window',
  stage_id: 'earlier',
  recipient_key: 'manager',
  mail_to: 'current@example.test',
  state: 'sent',
  reason: null,
  current: true,
  created_at: '2026-10-01T00:00:00Z',
  sent_at: '2026-10-01T00:01:00Z',
};

function currentPage() {
  return {
    items: Array.from({ length: 2000 }, (_, index) => ({
      ...CURRENT,
      id: `delivery-${String(index)}`,
    })),
  };
}

function OutcomeControls() {
  const { setLanguage } = useLanguage();
  const [policy, setPolicy] = useState(NOTICE_POLICY);
  return (
    <>
      <button
        onClick={() => {
          setLanguage('en');
        }}
      >
        English
      </button>
      <button
        onClick={() => {
          setPolicy({ stages: policy.stages.toReversed() });
        }}
      >
        Reverse
      </button>
      <GrantNoticeDeliveries grant={{ ...MANAGED_GRANT, notice_policy: policy }} />
    </>
  );
}

async function loadArchivedPage() {
  const formattedDates = vi.spyOn(formatting, 'formatDateTime');
  renderPeople(
    <GrantNoticeDeliveries grant={{ ...MANAGED_GRANT, notice_policy: NOTICE_POLICY }} />,
    { withSession: false },
  );
  const load = await screen.findByRole('button', {
    name: 'Загрузить более ранние отметки',
    hidden: true,
  });
  expect(load).toBeVisible();
  const initialFormats = formattedDates.mock.calls.length;
  fireEvent.click(load);
  return { formattedDates, initialFormats };
}

describe('grant notice delivery history', () => {
  it('keeps delivery history visible without a saved policy', async () => {
    vi.spyOn(api, 'listGrantNotices').mockResolvedValue({ items: [CURRENT] });
    renderPeople(<GrantNoticeDeliveries grant={{ ...MANAGED_GRANT, notice_policy: null }} />, {
      withSession: false,
    });
    expect(await screen.findByText('current@example.test')).toBeVisible();
    expect(screen.getByText('Принято почтовым сервером')).toBeVisible();
  });
  it('refreshes a memoized recipient when the server changes its outcome', async () => {
    const list = vi
      .spyOn(api, 'listGrantNotices')
      .mockResolvedValueOnce({ items: [CURRENT] })
      .mockResolvedValueOnce({ items: [{ ...CURRENT, state: 'uncertain', sent_at: null }] });
    renderPeople(<GrantNoticeDeliveries grant={MANAGED_GRANT} />, { withSession: false });
    expect(await screen.findByText('Принято почтовым сервером')).toBeVisible();
    try {
      act(() => {
        focusManager.setFocused(false);
        focusManager.setFocused(true);
      });
      expect(await screen.findByText('Исход неизвестен')).toBeVisible();
      expect(screen.queryByText('Принято почтовым сервером')).not.toBeInTheDocument();
      expect(screen.getByText('current@example.test')).toBeVisible();
      expect(list).toHaveBeenCalledTimes(2);
    } finally {
      focusManager.setFocused(undefined);
    }
  });

  it('updates memoized labels when policy or language changes without refetching outcomes', async () => {
    const list = vi.spyOn(api, 'listGrantNotices').mockResolvedValue({ items: [CURRENT] });
    const formattedDates = vi.spyOn(formatting, 'formatDateTime');
    renderPeople(<OutcomeControls />, { withSession: false });
    expect(await screen.findByText('Предупреждение 1')).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Reverse' }));
    expect(await screen.findByText('Предупреждение 2')).toBeVisible();
    expect(formattedDates).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole('button', { name: 'English' }));
    expect(await screen.findByText('Warning 2')).toBeVisible();
    expect(screen.getByText('Accepted by mail server')).toBeVisible();
    expect(formattedDates).toHaveBeenCalledTimes(2);
    expect(screen.getByText(formattedDates.mock.results[1]?.value as string)).toBeVisible();
    expect(list).toHaveBeenCalledTimes(1);
  });

  it('formats distinct sent timestamps once while keeping every recipient', async () => {
    const formattedDates = vi.spyOn(formatting, 'formatDateTime');
    vi.spyOn(api, 'listGrantNotices').mockResolvedValue({
      items: [
        CURRENT,
        { ...CURRENT, id: 'same-time' },
        {
          ...CURRENT,
          id: 'later-time',
          sent_at: '2026-10-02T00:01:00Z',
        },
        { ...CURRENT, id: 'pending', state: 'pending', sent_at: null },
      ],
    });
    renderPeople(<GrantNoticeDeliveries grant={MANAGED_GRANT} />, { withSession: false });
    expect(await screen.findByText('Ожидает отправки')).toBeVisible();
    expect(screen.getAllByRole('listitem')).toHaveLength(4);
    expect(document.querySelectorAll('time')).toHaveLength(3);
    expect(formattedDates).toHaveBeenCalledTimes(2);
    expect(formattedDates).toHaveBeenNthCalledWith(1, CURRENT.sent_at, 'ru');
    expect(formattedDates).toHaveBeenNthCalledWith(2, '2026-10-02T00:01:00Z', 'ru');
  });

  it.each([500, 403])(
    'handles an archived-page HTTP %i without raw errors or false delivery',
    async (status) => {
      vi.spyOn(api, 'listGrantNotices')
        .mockResolvedValueOnce(currentPage())
        .mockRejectedValueOnce(new ApiError(status, 'private backend diagnostic'));
      const { formattedDates, initialFormats } = await loadArchivedPage();
      if (status === 403) {
        expect(await screen.findByText('Недостаточно прав')).toBeVisible();
        expect(screen.queryByText('current@example.test')).not.toBeInTheDocument();
        expect(
          screen.queryByRole('button', { name: 'Загрузить более ранние отметки' }),
        ).not.toBeInTheDocument();
      } else {
        expect(await screen.findByRole('alert', { hidden: true })).toBeVisible();
        expect(screen.getAllByText('current@example.test', { selector: 'span' })).toHaveLength(
          2000,
        );
        const more = screen.getByRole('button', {
          name: 'Загрузить более ранние отметки',
          hidden: true,
        });
        expect(more).toBeVisible();
        expect(more).toBeEnabled();
      }
      const renderedText = document.body.textContent;
      expect(renderedText).not.toContain('private backend diagnostic');
      expect(renderedText).not.toContain('Отметок доставки пока нет.');
      expect(initialFormats).toBe(1);
      expect(formattedDates).toHaveBeenCalledTimes(initialFormats);
    },
  );

  it('loads the archived tail using the last recipient identity, without discarding current outcomes', async () => {
    const list = vi
      .spyOn(api, 'listGrantNotices')
      .mockResolvedValueOnce(currentPage())
      .mockResolvedValueOnce({
        items: [
          {
            ...CURRENT,
            id: 'historical-delivery',
            window_id: 'previous-window',
            mail_to: 'previous@example.test',
            state: 'uncertain',
            current: false,
            sent_at: null,
          },
        ],
      });
    const { formattedDates, initialFormats } = await loadArchivedPage();
    // Absence is normal while the page is loading: do not construct a full
    // 2,000-row DOM error on each intermediate query before React commits it.
    await waitFor(() => {
      expect(screen.queryByText('previous@example.test', { selector: 'span' })).toBeVisible();
    });
    await waitFor(() => {
      expect(list).toHaveBeenLastCalledWith('person', 'grant', 'delivery-1999');
    });
    expect(screen.getAllByText('Принято почтовым сервером', { selector: 'span' })).toHaveLength(
      2000,
    );
    expect(screen.getByText('Исход неизвестен')).toBeVisible();
    expect(screen.getByText(/Не отправляйте повторно без проверки внешнего исхода/)).toBeVisible();
    expect(initialFormats).toBe(1);
    expect(formattedDates).toHaveBeenCalledTimes(initialFormats + 1);
    expect(document.querySelectorAll('time')).toHaveLength(2000);
    expect(
      screen.queryByRole('button', { name: 'Загрузить более ранние отметки', hidden: true }),
    ).not.toBeInTheDocument();
  });
});
