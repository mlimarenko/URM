import { useState } from 'react';
import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, expect, it, vi } from 'vitest';
import { api } from '@/api';
import { renderPeople } from '@/test/people-render';
import { ProcessAccessSettings } from './process-access-settings';
import {
  grantNoticePolicyErrors,
  newNoticeStage,
  type GrantNoticeDraft,
} from './process-access-settings-model';

vi.mock('@/hooks/use-session', () => ({
  useSession: () => ({ can: () => false }),
}));

beforeEach(() => {
  vi.restoreAllMocks();
});

function Editor({
  initial = { stages: [] },
  disabled = false,
}: {
  initial?: GrantNoticeDraft;
  disabled?: boolean;
}) {
  const [value, onChange] = useState(initial);
  return (
    <ProcessAccessSettings
      value={value}
      onChange={onChange}
      errors={grantNoticePolicyErrors(value)}
      attempted
      disabled={disabled}
    />
  );
}

it('configures an arbitrary number of draft stages without an API mutation or implicit mail', async () => {
  const sources = vi.spyOn(api, 'listSources');
  renderPeople(<Editor />, { withSession: false });
  expect(screen.queryByRole('listitem')).toBeNull();
  for (let n = 0; n < 3; n++)
    await userEvent.click(screen.getByRole('button', { name: 'Добавить предупреждение' }));
  expect(screen.getAllByRole('listitem')).toHaveLength(3);
  expect(
    screen
      .getAllByRole('textbox', { name: /Заголовок/ })
      .every((field) => (field as HTMLInputElement).value === ''),
  ).toBe(true);
  expect(sources).not.toHaveBeenCalled();
});

it('preserves stable identities, timing, recipients and text when reordering or removing drafts', async () => {
  const stages = [7, 2, 0].map((amount, index) => ({
    ...newNoticeStage(),
    id: `stage-${String(index)}`,
    amount,
    subject: `Subject ${String(index)}`,
    body: `Body ${String(index)}`,
    recipient: index === 1 ? ('manager' as const) : ('holder' as const),
  }));
  const onChange = vi.fn();
  const { unmount } = renderPeople(
    <ProcessAccessSettings value={{ stages }} onChange={onChange} errors={{}} attempted={false} />,
    { withSession: false },
  );
  await userEvent.click(screen.getByRole('button', { name: 'Поднять предупреждение 3' }));
  expect(onChange).toHaveBeenLastCalledWith({ stages: [stages[0], stages[2], stages[1]] });
  // Controlled value is the only source of truth; a click does not mutate it.
  const secondRow = screen.getAllByRole('listitem')[1];
  if (!secondRow) throw new Error('Missing second stage');
  expect(within(secondRow).getByLabelText('Заголовок')).toHaveValue('Subject 1');
  unmount();
  const [first, second, third] = stages;
  if (!first || !second || !third) throw new Error('Incomplete stage fixture');
  renderPeople(
    <ProcessAccessSettings
      value={{ stages: [first, third, second] }}
      onChange={onChange}
      errors={{}}
      attempted={false}
    />,
    { withSession: false },
  );
  await userEvent.click(screen.getByRole('button', { name: 'Удалить предупреждение 2' }));
  expect(onChange).toHaveBeenLastCalledWith({ stages: [stages[0], stages[1]] });
});

it('bounds stages to twenty and disables every control for a non-draft inspector', () => {
  const initial = { stages: Array.from({ length: 20 }, () => newNoticeStage()) };
  const { unmount } = renderPeople(<Editor initial={initial} />, { withSession: false });
  expect(screen.getByRole('button', { name: 'Добавить предупреждение' })).toBeDisabled();
  unmount();
  renderPeople(<Editor initial={{ stages: [newNoticeStage()] }} disabled />, {
    withSession: false,
  });
  for (const control of screen.getAllByRole('button')) expect(control).toBeDisabled();
  for (const control of screen.getAllByRole('textbox')) expect(control).toBeDisabled();
});
