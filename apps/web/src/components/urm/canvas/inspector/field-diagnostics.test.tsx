import { describe, expect, it } from 'vitest';
import { render, screen } from '@testing-library/react';
import { I18nProvider } from '@/i18n/I18nProvider';
import type { Violation } from '@/api';
import { FieldDiagnostics, NodeDiagnostics } from './field-diagnostics';
import { fieldErrorId } from './field-ids';

const violation: Violation = {
  node_id: 'a',
  code: 'required_input',
  path: '/nodes/0/inputs/host',
  message: 'node ‘a’: action requires input ‘host’',
};

function renderField(violations: Violation[]) {
  return render(
    <I18nProvider>
      <FieldDiagnostics id="errors" violations={violations} />
    </I18nProvider>,
  );
}

describe('field diagnostics', () => {
  it('renders nothing for a clean field', () => {
    const { container } = renderField([]);
    expect(container).toBeEmptyDOMElement();
  });

  it('exposes violations as an alert list with a linking id', () => {
    renderField([violation]);
    const alert = screen.getByRole('alert');
    expect(alert).toHaveAttribute('id', 'errors');
    expect(alert).toHaveTextContent('Заполните обязательный параметр');
    expect(alert).not.toHaveTextContent(violation.message);
  });

  it('builds a stable, HTML-safe id', () => {
    expect(fieldErrorId('a', 'values/some key')).not.toBe(fieldErrorId('a', 'values/some-key'));
  });

  it('renders node-level violations separately', () => {
    render(
      <I18nProvider>
        <NodeDiagnostics violations={[violation]} />
      </I18nProvider>,
    );
    expect(screen.getByText('Ошибки блока')).toBeInTheDocument();
    expect(screen.getByRole('alert')).toHaveTextContent('Заполните обязательный параметр');
  });
});
