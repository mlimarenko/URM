import { describe, expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { I18nProvider } from '@/i18n/I18nProvider';
import { BindingField } from './binding-field';
import { buildReferences } from './references';

function renderField(props: Parameters<typeof BindingField>[0]) {
  return render(
    <I18nProvider>
      <BindingField {...props} />
    </I18nProvider>,
  );
}

describe('binding field reference picker', () => {
  it('offers only the references it is given and inserts a template reference', async () => {
    const onChange = vi.fn();
    renderField({
      value: '',
      onChange,
      label: 'Значение',
      mode: 'template',
      references: [
        { namespace: 'steps', options: ['steps.first.output.id'] },
        { namespace: 'run', options: ['run.id'] },
      ],
    });
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    expect(screen.getByRole('button', { name: 'steps.first.output.id' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'steps.later.output.dn' })).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'steps.first.output.id' }));
    expect(onChange).toHaveBeenCalledWith('{{ steps.first.output.id }}');
  });

  it('inserts a bare reference for expression fields', async () => {
    const onChange = vi.fn();
    renderField({
      value: '',
      onChange,
      label: 'Условие',
      mode: 'bare',
      references: [{ namespace: 'run', options: ['run.id'] }],
    });
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    await userEvent.click(screen.getByRole('button', { name: 'run.id' }));
    expect(onChange).toHaveBeenCalledWith('run.id');
  });

  it('never offers a node own output at node entry', async () => {
    const references = buildReferences({
      nodes: [
        { id: 'first', type: 'action', action: 'directory.add' },
        { id: 'later', type: 'action', action: 'directory.add' },
      ],
      start: 'first',
      edges: [{ from: 'first', to: 'later' }],
      context: { phase: 'NODE_ENTRY', nodeId: 'later' },
      catalog: [
        {
          name: 'directory.add',
          package: 'directory',
          ...mockPluginIdentity,
          form_check: false,
          provider_kinds: [],
          inputs_schema: {},
          outputs_schema: {
            type: 'object',
            properties: { dn: { type: 'string' } },
            required: ['dn'],
          },
          undo: null,
        },
      ],
      formFields: [],
    });
    renderField({ value: '', onChange: vi.fn(), label: 'Условие', mode: 'bare', references });
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    expect(screen.getByRole('button', { name: 'steps.first.output.dn' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'steps.later.output.dn' })).toBeNull();
  });

  it('reports when no reference can be inserted', async () => {
    renderField({ value: '', onChange: vi.fn(), label: 'Условие', mode: 'bare', references: [] });
    await userEvent.click(screen.getByRole('button', { name: 'Вставить ссылку' }));
    expect(screen.getByText('Доступных ссылок нет.')).toBeInTheDocument();
  });
});
import { mockPluginIdentity } from '@/mocks/db';
