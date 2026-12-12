import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import {
  SaveGuardContext,
  type SaveGuardRegistration,
} from '@/components/urm/canvas/inspector/save-guard';
import { ProcessExports } from './process-exports';

const schema = {
  type: 'object',
  title: 'Outputs',
  additionalProperties: false,
  properties: { count: { type: 'integer', title: 'Count' } },
  required: ['count'],
};

describe('process exports', () => {
  it('keeps conditional output expressions when another value changes', async () => {
    const change = vi.fn();
    const conditional = {
      type: 'object',
      title: 'Outputs',
      properties: {
        enabled: { type: 'boolean', title: 'Enabled' },
        name: { type: 'string', title: 'Name' },
        detail: {
          type: 'string',
          title: 'Detail',
          'x-urm-visible-if': { field: 'enabled', operator: '==', literal: true },
        },
      },
      required: [],
    };
    render(
      <I18nProvider>
        <ProcessExports
          schema={conditional}
          outputs={{ enabled: '{{ form.enabled }}', detail: '{{ form.detail }}', name: 'a' }}
          readOnly={false}
          references={() => []}
          onChange={change}
        />
      </I18nProvider>,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Выходы процесса' }));
    fireEvent.change(screen.getByRole('textbox', { name: 'Name' }), { target: { value: 'b' } });
    await userEvent.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    expect((change.mock.calls[0] as [unknown, unknown])[1]).toEqual({
      enabled: '{{ form.enabled }}',
      detail: '{{ form.detail }}',
      name: 'b',
    });
  });
  it('blocks applying an invalid optional numeric draft until corrected', async () => {
    const change = vi.fn();
    render(
      <I18nProvider>
        <ProcessExports
          schema={{ ...schema, required: [] }}
          outputs={{ count: 7 }}
          readOnly={false}
          references={() => []}
          onChange={change}
        />
      </I18nProvider>,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Выходы процесса' }));
    fireEvent.change(screen.getByRole('spinbutton', { name: 'Count' }), {
      target: { value: '2.5' },
    });
    expect(screen.getByRole('button', { name: 'Применить к черновику' })).toBeDisabled();
    expect(change).not.toHaveBeenCalled();
    fireEvent.change(screen.getByRole('spinbutton', { name: 'Count' }), { target: { value: '8' } });
    await userEvent.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    expect((change.mock.calls[0] as [unknown, unknown])[1]).toEqual({ count: 8 });
  });
  it('applies a typed value and blocks saving a visible draft', async () => {
    const change = vi.fn();
    let registration: SaveGuardRegistration | undefined;
    render(
      <I18nProvider>
        <SaveGuardContext.Provider
          value={(next) => {
            registration = next;
            return () => {
              registration = undefined;
            };
          }}
        >
          <ProcessExports
            schema={schema}
            outputs={{ count: 1 }}
            readOnly={false}
            references={() => []}
            onChange={change}
          />
        </SaveGuardContext.Provider>
      </I18nProvider>,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Выходы процесса' }));
    fireEvent.change(screen.getByRole('spinbutton', { name: 'Count' }), {
      target: { value: '42' },
    });
    expect(registration?.hasDraft).toBe(true);
    expect(registration?.guard()).toBe(false);
    await userEvent.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    const [appliedSchema, appliedValues] = change.mock.calls[0] as [
      Record<string, unknown>,
      unknown,
    ];
    expect(appliedSchema.properties).toEqual({ count: { type: 'integer', title: 'Count' } });
    expect(appliedValues).toEqual({ count: 42 });
    expect(registration).toBeUndefined();
  });

  it('refuses a secret output schema and does not allow applying it', async () => {
    render(
      <I18nProvider>
        <ProcessExports
          schema={{
            ...schema,
            properties: { password: { type: 'string', title: 'Password', writeOnly: true } },
          }}
          outputs={{}}
          readOnly={false}
          references={() => []}
          onChange={vi.fn()}
        />
      </I18nProvider>,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Выходы процесса' }));
    expect(screen.getByText('Выходы не могут содержать секретные поля.')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Применить к черновику' })).toBeDisabled();
  });

  it('inserts a graph reference and passes the destination schema to the picker', async () => {
    const change = vi.fn();
    const references = vi.fn(() => [
      { namespace: 'steps' as const, options: ['steps.producer.output.count'] },
    ]);
    render(
      <I18nProvider>
        <ProcessExports
          schema={schema}
          outputs={{ count: 1 }}
          readOnly={false}
          references={references}
          onChange={change}
        />
      </I18nProvider>,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Выходы процесса' }));
    await userEvent.click(screen.getByRole('button', { name: 'Ссылка / выражение' }));
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    await userEvent.click(screen.getByRole('button', { name: 'steps.producer.output.count' }));
    await userEvent.click(screen.getByRole('button', { name: 'Применить к черновику' }));
    expect((change.mock.calls[0] as [unknown, unknown])[1]).toEqual({
      count: '{{ steps.producer.output.count }}',
    });
    expect(references.mock.calls.length).toBeGreaterThan(0);
  });

  it('allows inspection without edits in read-only mode', async () => {
    const change = vi.fn();
    render(
      <I18nProvider>
        <ProcessExports
          schema={schema}
          outputs={{ count: 1 }}
          readOnly
          references={() => []}
          onChange={change}
        />
      </I18nProvider>,
    );
    await userEvent.click(screen.getByRole('button', { name: 'Выходы процесса' }));
    expect(screen.getByRole('spinbutton', { name: 'Count' })).toBeDisabled();
    expect(screen.queryByRole('button', { name: 'Применить к черновику' })).not.toBeInTheDocument();
    expect(change).not.toHaveBeenCalled();
  });
});
