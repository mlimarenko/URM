import { useState } from 'react';
import { fireEvent, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { api, type GrantNoticePolicy } from '@/api';
import { renderPeople } from '@/test/people-render';
import { ProcessAccessInput } from './process-access-input';
import { SaveGuardContext, type SaveGuardRegistration } from './canvas/inspector/save-guard';

vi.mock('@/hooks/use-session', () => ({ useSession: () => ({ can: () => false }) }));

const POLICY: GrantNoticePolicy = {
  stages: [
    {
      id: 'first',
      timing: { kind: 'before_expiry', offset_seconds: 604800 },
      recipients: { kind: 'holder' },
      source_id: '11111111-1111-4111-8111-111111111111',
      subject: 'Access expires {days}',
      body: '',
    },
  ],
};

it('requires an explicit replacement for missing or expression-bound policy', () => {
  const onChange = vi.fn<(policy: GrantNoticePolicy) => void>();
  renderPeople(<ProcessAccessInput value="{{ form.policy }}" onChange={onChange} />, {
    withSession: false,
  });
  expect(screen.getByRole('alert')).toBeVisible();
  expect(onChange).not.toHaveBeenCalled();
  expect(screen.queryByRole('button', { name: 'Добавить предупреждение' })).not.toBeInTheDocument();
  fireEvent.click(
    screen.getByRole('button', { name: 'Задать пустую политику внешних предупреждений' }),
  );
  expect(onChange).toHaveBeenCalledExactlyOnceWith({ stages: [] });
});

it('persists partial changes to the process draft and blocks save until policy is valid', () => {
  const register = vi.fn<(registration: SaveGuardRegistration) => () => void>(() => vi.fn());
  const reads = vi.spyOn(api, 'listGrants');
  function Harness() {
    const [value, setValue] = useState<GrantNoticePolicy>({ stages: [] });
    return (
      <SaveGuardContext.Provider value={register}>
        <ProcessAccessInput value={value} onChange={setValue} />
        <output data-testid="policy">{JSON.stringify(value)}</output>
      </SaveGuardContext.Provider>
    );
  }
  renderPeople(<Harness />, { withSession: false });
  expect(register.mock.lastCall?.[0].guard()).toBe(true);
  fireEvent.click(screen.getByRole('button', { name: 'Добавить предупреждение' }));
  const value = JSON.parse(screen.getByTestId('policy').textContent) as GrantNoticePolicy;
  expect(value.stages).toHaveLength(1);
  expect(value.stages[0]?.id).toBeTruthy();
  expect(register.mock.lastCall?.[0].hasDraft).toBe(true);
  expect(register.mock.lastCall?.[0].guard()).toBe(false);
  expect(reads).not.toHaveBeenCalled();
});

it('restores fields from external undo without overwriting the authored policy', () => {
  const onChange = vi.fn<(policy: GrantNoticePolicy) => void>();
  function Harness() {
    const [value, setValue] = useState(POLICY);
    return (
      <>
        <ProcessAccessInput
          value={value}
          onChange={(next) => {
            onChange(next);
            setValue(next);
          }}
        />
        <button
          onClick={() => {
            setValue({ stages: [] });
          }}
        >
          Clear snapshot
        </button>
        <button
          onClick={() => {
            setValue(POLICY);
          }}
        >
          Undo snapshot
        </button>
      </>
    );
  }
  renderPeople(<Harness />, { withSession: false });
  expect(screen.getByLabelText('Заголовок')).toHaveValue('Access expires {days}');
  fireEvent.change(screen.getByLabelText('Заголовок'), { target: { value: 'New subject' } });
  expect(onChange.mock.lastCall?.[0].stages[0]?.subject).toBe('New subject');
  fireEvent.click(screen.getByRole('button', { name: 'Clear snapshot' }));
  expect(screen.queryByLabelText('Заголовок')).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Undo snapshot' }));
  expect(screen.getByLabelText('Заголовок')).toHaveValue('Access expires {days}');
  expect(onChange).toHaveBeenCalledTimes(1);
});
