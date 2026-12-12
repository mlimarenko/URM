import { useState } from 'react';
import { describe, expect, it } from 'vitest';
import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { renderWithProviders } from '@/test/render';
import { FormPreview } from './form-preview';

const schema = {
  type: 'object',
  title: 'Onboarding',
  properties: {
    login: { type: 'string', title: 'Login', default: 'guest' },
    enabled: { type: 'boolean', title: 'Enabled', default: false },
    count: { type: 'integer', title: 'Count', default: 0 },
    token: { type: 'string', title: 'Token', writeOnly: true, format: 'password', default: 'leak' },
  },
  required: ['login'],
  additionalProperties: false,
};

describe('form preview', () => {
  it('uses the schema form visibility walk and never restores a hidden secret', async () => {
    const conditional = {
      ...schema,
      properties: {
        enabled: schema.properties.enabled,
        token: {
          ...schema.properties.token,
          'x-urm-visible-if': { field: 'enabled', operator: '==', literal: true },
        },
      },
      required: [],
    };
    renderWithProviders(<FormPreview schema={conditional} />);
    expect(screen.queryByLabelText('Token')).toBeNull();
    await userEvent.click(screen.getByLabelText('Enabled'));
    expect(screen.getByLabelText('Token')).toHaveValue('');
    await userEvent.type(screen.getByLabelText('Token'), 'ephemeral');
    await userEvent.click(screen.getByLabelText('Enabled'));
    expect(screen.queryByLabelText('Token')).toBeNull();
    await userEvent.click(screen.getByLabelText('Enabled'));
    expect(screen.getByLabelText('Token')).toHaveValue('');
  });
  it('renders typed defaults but never surfaces a secret default', () => {
    renderWithProviders(<FormPreview schema={schema} />);
    expect(screen.getByLabelText('Login')).toHaveValue('guest');
    expect(screen.getByLabelText('Enabled')).not.toBeChecked();
    expect(screen.getByLabelText('Count')).toHaveValue(0);
    const token = screen.getByLabelText('Token');
    expect(token).toHaveAttribute('type', 'password');
    expect(token).toHaveValue('');
    expect(
      screen.getByText('Значения секретов в предпросмотре временные и никогда не сохраняются.'),
    ).toBeInTheDocument();
  });

  it('resets the ephemeral value when the schema changes', async () => {
    function Swapper() {
      const [current, setCurrent] = useState(schema);
      return (
        <>
          <button
            type="button"
            onClick={() => {
              setCurrent({
                ...schema,
                properties: {
                  ...schema.properties,
                  login: { type: 'string', title: 'Login', default: 'member' },
                },
              });
            }}
          >
            swap
          </button>
          <FormPreview schema={current} />
        </>
      );
    }
    renderWithProviders(<Swapper />);
    const input = screen.getByLabelText('Login');
    await userEvent.clear(input);
    await userEvent.type(input, 'custom');
    expect(input).toHaveValue('custom');

    await userEvent.click(screen.getByRole('button', { name: 'swap' }));
    expect(await screen.findByLabelText('Login')).toHaveValue('member');
  });

  it('disables its controls when shown read-only', () => {
    renderWithProviders(<FormPreview schema={schema} readOnly />);
    expect(screen.getByLabelText('Login')).toBeDisabled();
  });
});
