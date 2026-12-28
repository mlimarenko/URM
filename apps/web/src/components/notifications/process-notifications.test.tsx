import { createApiMock } from '@/test/mocks';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithProviders } from '@/test/render';
import type { ProcessNotificationRule, Source } from '@/api';
import { ProcessNotifications } from './process-notifications';

const { listNotificationRecipients, listSources } = vi.hoisted(() => ({
  listNotificationRecipients: vi.fn(),
  listSources: vi.fn(),
}));
vi.mock('@/api', (original) =>
  createApiMock(original, { listNotificationRecipients, listSources }),
);
const recipientId = '6066b744-36d9-4c20-a882-ed18abc92e85';
const smtpSource: Source = {
  id: '8c6f2a4e-1b2d-4f3a-9c5e-7d8f0a1b2c3d',
  name: 'Почтовый транспорт',
  kind: 'notify.smtp',
  config: {},
  can_create_person: false,
  requires_person_approval: false,
  sync_requested_at: null,
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
};
const original: ProcessNotificationRule = {
  id: 'done',
  event: 'run.succeeded',
  subject: 'Saved subject',
  body: 'Saved body',
  recipients: { initiator: true, principal_ids: [] },
  channels: ['portal'],
};
const smtpRule: ProcessNotificationRule = {
  ...original,
  channels: ['portal', 'smtp'],
  smtp: { source_id: smtpSource.id, recipients: ['ops@example.invalid'] },
};

type User = ReturnType<typeof userEvent.setup>;

/** Открывает редактор на пустом значении и добавляет одно правило. */
async function addNotification(user: User) {
  await user.click(screen.getByRole('button', { name: 'Уведомления: 0' }));
  await user.click(screen.getByRole('button', { name: 'Добавить уведомление' }));
}

/** Включает SMTP и выбирает единственный источник вручную. */
async function enableSmtpWithSource(user: User) {
  await user.click(screen.getByRole('checkbox', { name: 'Электронная почта (SMTP)' }));
  await user.click(await screen.findByRole('combobox', { name: 'Источник SMTP' }));
  await user.click(await screen.findByRole('option', { name: 'Почтовый транспорт' }));
}

/** Рендерит пустой редактор, добавляет правило, включает SMTP и выбирает источник. */
async function openSmtpRule(onChange: (rules: ProcessNotificationRule[]) => void) {
  const user = userEvent.setup();
  renderWithProviders(<ProcessNotifications readOnly={false} onChange={onChange} />);
  await addNotification(user);
  await enableSmtpWithSource(user);
  return user;
}

/** Открывает редактор и включает SMTP, не выбирая источник. */
async function openSmtpWithoutSource() {
  const user = userEvent.setup();
  renderWithProviders(<ProcessNotifications readOnly={false} onChange={vi.fn()} />);
  await addNotification(user);
  await user.click(screen.getByRole('checkbox', { name: 'Электронная почта (SMTP)' }));
  return user;
}

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.setItem('urm.language', 'ru');
  listSources.mockResolvedValue([smtpSource]);
  listNotificationRecipients.mockResolvedValue({
    items: [{ id: recipientId, display_name: 'Тестовый получатель' }],
    total: 1,
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('process notification editor', () => {
  it('adds collision-free rule IDs on HTTP without changing saved rules', async () => {
    vi.stubGlobal('crypto', {
      getRandomValues: globalThis.crypto.getRandomValues.bind(globalThis.crypto),
    });
    const saved = { ...original, id: 'notice_2' };
    const change = vi.fn();
    const user = userEvent.setup();
    renderWithProviders(
      <ProcessNotifications value={[saved]} readOnly={false} onChange={change} />,
    );
    await user.click(screen.getByRole('button', { name: 'Уведомления: 1' }));
    await user.click(screen.getByRole('button', { name: 'Добавить уведомление' }));
    await user.click(screen.getByRole('button', { name: 'Добавить уведомление' }));
    await user.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    const rules = change.mock.calls[0]?.[0] as ProcessNotificationRule[];
    expect(rules).toHaveLength(3);
    expect(rules[0]).toEqual(saved);
    expect(new Set(rules.map((rule) => rule.id)).size).toBe(3);
    expect(saved).toEqual({ ...original, id: 'notice_2' });
  });
  it('preserves a pasted list of 100 valid addresses beyond ten thousand characters', async () => {
    const change = vi.fn();
    const user = await openSmtpRule(change);
    const addresses = Array.from(
      { length: 100 },
      (_, index) => `${'a'.repeat(60)}${String(index)}@${'b'.repeat(55)}.example.invalid`,
    );
    const text = addresses.join('\n');
    const input = screen.getByLabelText('Адреса электронной почты');
    expect(text.length).toBeGreaterThan(10000);
    expect(input).not.toHaveAttribute('maxlength');
    await user.click(input);
    await user.paste(text);
    expect(input).toHaveValue(text);
    await user.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    expect(change).toHaveBeenCalledWith([
      expect.objectContaining({ smtp: { source_id: smtpSource.id, recipients: addresses } }),
    ]);
  });
  it('resolves selected recipient names outside the search page in a read-only publication', async () => {
    listNotificationRecipients.mockImplementation((query: { ids?: string }) =>
      Promise.resolve({
        items: query.ids ? [{ id: recipientId, display_name: 'Сохранённый получатель' }] : [],
        total: query.ids ? 1 : 0,
      }),
    );
    renderWithProviders(
      <ProcessNotifications
        value={[{ ...original, recipients: { initiator: false, principal_ids: [recipientId] } }]}
        readOnly
        onChange={vi.fn()}
      />,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Уведомления: 1' }));
    expect(await screen.findByText('Сохранённый получатель')).toBeInTheDocument();
    expect(listNotificationRecipients).toHaveBeenCalledWith({ ids: recipientId, limit: 100 });
    expect(screen.queryByText(recipientId)).not.toBeInTheDocument();
  });
  it('creates a portal rule only on explicit apply, preserving custom literal text and audience', async () => {
    const change = vi.fn();
    const user = userEvent.setup();
    renderWithProviders(<ProcessNotifications readOnly={false} onChange={change} />);
    await addNotification(user);
    await user.clear(screen.getByLabelText('Заголовок'));
    await user.type(screen.getByLabelText('Заголовок'), 'Готово — без SMTP');
    await user.clear(screen.getByLabelText('Текст сообщения'));
    await user.type(screen.getByLabelText('Текст сообщения'), 'Сохранённый текст');
    await user.click(await screen.findByRole('option', { name: 'Тестовый получатель' }));
    expect(screen.getByText(/Все сотрудники из показанных результатов уже добавлены/)).toBeVisible();
    expect(change).not.toHaveBeenCalled();
    expect(screen.getByText('Канал: портал')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    expect(change).toHaveBeenCalledWith([
      expect.objectContaining({
        event: 'run.succeeded',
        subject: 'Готово — без SMTP',
        body: 'Сохранённый текст',
        recipients: { initiator: true, principal_ids: [recipientId] },
        channels: ['portal'],
      }),
    ]);
  });
  it('rejects no recipient and preserves the published value after canceling local edits', async () => {
    const change = vi.fn();
    const user = userEvent.setup();
    renderWithProviders(
      <ProcessNotifications value={[original]} readOnly={false} onChange={change} />,
    );
    await user.click(screen.getByRole('button', { name: 'Уведомления: 1' }));
    await user.click(screen.getByRole('checkbox', { name: 'Инициатор запуска' }));
    expect(screen.getByRole('button', { name: 'Применить к черновику' })).toBeDisabled();
    expect(screen.getByRole('alert')).toHaveTextContent('Выберите инициатора');
    await user.clear(screen.getByLabelText('Заголовок'));
    await user.type(screen.getByLabelText('Заголовок'), 'Discarded');
    await user.click(screen.getByRole('button', { name: 'Отмена' }));
    await user.click(screen.getByRole('button', { name: 'Уведомления: 1' }));
    expect(screen.getByLabelText('Заголовок')).toHaveValue('Saved subject');
    expect(change).not.toHaveBeenCalled();
  });
  it('shows a plain-text preview without interpreting HTML and never modifies a publication', async () => {
    const change = vi.fn();
    const user = userEvent.setup();
    renderWithProviders(
      <ProcessNotifications
        value={[{ ...original, body: '<script>never execute</script>' }]}
        readOnly
        onChange={change}
      />,
    );
    await user.click(screen.getByRole('button', { name: 'Уведомления: 1' }));
    expect(screen.getByLabelText('Заголовок')).toBeDisabled();
    expect(
      within(screen.getByRole('region', { name: 'Предпросмотр сообщения' })).getByText(
        '<script>never execute</script>',
      ),
    ).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Применить к черновику' })).not.toBeInTheDocument();
    expect(listNotificationRecipients).not.toHaveBeenCalled();
    await user.click(screen.getByText('Закрыть', { selector: 'button' }));
    expect(change).not.toHaveBeenCalled();
  });
  it('displays recipient load failures without losing an already configured initiator', async () => {
    listNotificationRecipients.mockRejectedValue(new Error('raw backend details'));
    renderWithProviders(
      <ProcessNotifications value={[original]} readOnly={false} onChange={vi.fn()} />,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Уведомления: 1' }));
    await waitFor(() => {
      expect(screen.getByRole('alert')).toHaveTextContent('Не удалось загрузить');
    });
    expect(screen.queryByText('raw backend details')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Применить к черновику' })).toBeEnabled();
  });
});

describe('process notification SMTP channel', () => {
  it('selects an explicit SMTP source and addresses, serializing both on apply', async () => {
    const change = vi.fn<(rules: ProcessNotificationRule[]) => void>();
    const user = await openSmtpRule(change);
    await user.type(screen.getByLabelText('Адреса электронной почты'), 'ops@example.invalid');
    expect(listSources).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    expect(change).toHaveBeenCalledWith([
      expect.objectContaining({
        channels: ['portal', 'smtp'],
        recipients: { initiator: true, principal_ids: [] },
        smtp: { source_id: smtpSource.id, recipients: ['ops@example.invalid'] },
      }),
    ]);
  });
  it('omits the SMTP configuration when the channel is unchecked again', async () => {
    const change = vi.fn<(rules: ProcessNotificationRule[]) => void>();
    const user = userEvent.setup();
    renderWithProviders(
      <ProcessNotifications value={[smtpRule]} readOnly={false} onChange={change} />,
    );
    await user.click(screen.getByRole('button', { name: 'Уведомления: 1' }));
    await user.click(screen.getByRole('checkbox', { name: 'Электронная почта (SMTP)' }));
    await user.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    expect(change).toHaveBeenCalledWith([
      expect.objectContaining({
        channels: ['portal'],
        recipients: { initiator: true, principal_ids: [] },
      }),
    ]);
    const emitted = change.mock.calls[0]?.[0] ?? [];
    expect(emitted[0]).not.toHaveProperty('smtp');
  });
  it('shows the SMTP source and addresses in a read-only publication', async () => {
    renderWithProviders(<ProcessNotifications value={[smtpRule]} readOnly onChange={vi.fn()} />);
    await userEvent.click(screen.getByRole('button', { name: 'Уведомления: 1' }));
    expect(await screen.findByText('Почтовый транспорт')).toBeInTheDocument();
    expect(screen.getByText('ops@example.invalid')).toBeInTheDocument();
    expect(screen.getByText('Каналы: Портал, Электронная почта (SMTP)')).toBeInTheDocument();
  });
  it('disables apply while an SMTP address is invalid and never invents a recipient', async () => {
    const change = vi.fn<(rules: ProcessNotificationRule[]) => void>();
    const user = await openSmtpRule(change);
    await user.type(screen.getByLabelText('Адреса электронной почты'), 'not an address');
    expect(screen.getByRole('button', { name: 'Применить к черновику' })).toBeDisabled();
    expect(screen.getByRole('alert')).toHaveTextContent('Проверьте адреса');
    expect(change).not.toHaveBeenCalled();
  });
  it('reports an SMTP source load failure without inventing a source', async () => {
    listSources.mockRejectedValue(new Error('raw backend details'));
    await openSmtpWithoutSource();
    await waitFor(() => {
      expect(
        screen
          .getAllByRole('alert')
          .map((node) => node.textContent)
          .join(' '),
      ).toContain('Не удалось загрузить');
    });
    expect(screen.queryByText('raw backend details')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Применить к черновику' })).toBeDisabled();
  });
  it('shows an empty-source hint and no automatic first choice', async () => {
    listSources.mockResolvedValue([]);
    await openSmtpWithoutSource();
    expect(
      await screen.findByText(
        'Нет источников типа notify.smtp. Добавьте источник в разделе «Источники».',
      ),
    ).toBeInTheDocument();
    expect(screen.getByRole('combobox', { name: 'Источник SMTP' })).toBeDisabled();
  });
});
