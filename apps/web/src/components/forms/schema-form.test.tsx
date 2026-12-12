import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/react';
import { useState } from 'react';
import userEvent from '@testing-library/user-event';
import { I18nProvider } from '@/i18n/I18nProvider';
import { SchemaForm } from './schema-form';
import {
  initialFormValues,
  requiredFieldsPresent,
  supportsSchema,
  withDefaults,
  type JsonObject,
} from './schema-model';
import { launchFormAnswers, missingFormFields } from './launch-form-model';

const schema = {
  type: 'object',
  required: ['hosts', 'bind_password_ref'],
  properties: {
    hosts: { type: 'array', items: { type: 'string' } },
    bind_password_ref: { type: 'string', format: 'urm-secret-ref' },
    allow_writes: { type: 'boolean', default: false },
  },
};

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('provider schema form', () => {
  it('keeps a resolved confirmation identity read-only and out of entity pickers', async () => {
    const onChange = vi.fn();
    render(
      <I18nProvider>
        <SchemaForm
          schema={{
            type: 'object',
            properties: {
              username: { type: 'string', title: 'Target username', readOnly: true },
              group_id: { type: 'string', title: 'Target group', readOnly: true },
              enabled: { type: 'boolean', title: 'Target enabled', readOnly: true },
              confirm: { type: 'boolean', title: 'Confirm' },
            },
          }}
          value={{
            username: 'resolved-user',
            group_id: 'keycloak-group',
            enabled: false,
            confirm: false,
          }}
          secretNames={[]}
          attempted={false}
          onChange={onChange}
        />
      </I18nProvider>,
    );
    expect(screen.getByRole('textbox', { name: 'Target username' })).toHaveValue('resolved-user');
    expect(screen.getByRole('textbox', { name: 'Target group' })).toHaveValue('keycloak-group');
    expect(screen.getByRole('textbox', { name: 'Target group' })).toHaveAttribute('readonly');
    expect(screen.getByRole('checkbox', { name: 'Target enabled' })).toBeDisabled();
    await userEvent.type(screen.getByRole('textbox', { name: 'Target username' }), 'different');
    expect(onChange).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('checkbox', { name: 'Confirm' }));
    expect(onChange).toHaveBeenCalledWith(
      expect.objectContaining({ username: 'resolved-user', confirm: true }),
    );
  });
  it('removes hidden controls from the DOM and atomically clears secrets, restoring only defaults', async () => {
    const conditional = {
      type: 'object',
      required: ['credential'],
      properties: {
        enabled: { type: 'boolean', title: 'Enabled', default: false },
        note: {
          type: 'string',
          title: 'Note',
          default: 'fresh',
          'x-urm-visible-if': { field: 'enabled', operator: '==', literal: true },
        },
        credential: {
          type: 'string',
          title: 'Credential',
          writeOnly: true,
          'x-urm-visible-if': { field: 'enabled', operator: '==', literal: true },
        },
      },
    };
    const change = vi.fn();
    function Harness() {
      const [value, setValue] = useState<JsonObject>(() => initialFormValues(conditional));
      return (
        <SchemaForm
          schema={conditional}
          value={value}
          secretNames={[]}
          secretMode="value"
          attempted
          onChange={(next) => {
            change(next);
            setValue(next);
          }}
        />
      );
    }
    render(
      <I18nProvider>
        <Harness />
      </I18nProvider>,
    );
    expect(screen.queryByLabelText('Credential')).toBeNull();
    expect(screen.queryByLabelText('Note')).toBeNull();
    expect(screen.queryByRole('alert')).toBeNull();
    screen.getByRole('checkbox', { name: 'Enabled' }).focus();
    await userEvent.keyboard(' ');
    expect(screen.getByLabelText('Note')).toHaveValue('fresh');
    await userEvent.type(screen.getByLabelText('Credential'), 'sensitive');
    await userEvent.clear(screen.getByLabelText('Note'));
    await userEvent.type(screen.getByLabelText('Note'), 'cached');
    await userEvent.click(screen.getByRole('checkbox', { name: 'Enabled' }));
    expect(change).toHaveBeenLastCalledWith({ enabled: false });
    expect(screen.queryByLabelText('Credential')).toBeNull();
    expect(screen.queryByLabelText('Note')).toBeNull();
    await userEvent.click(screen.getByRole('checkbox', { name: 'Enabled' }));
    expect(screen.getByLabelText('Credential')).toHaveValue('');
    expect(screen.getByLabelText('Note')).toHaveValue('fresh');
    expect(change).toHaveBeenLastCalledWith({ enabled: true, note: 'fresh' });
  });
  it('requires and blocks a conditional field only while its predicate matches', async () => {
    const requirement = {
      type: 'object',
      required: ['enabled', 'reason'],
      properties: {
        enabled: { type: 'boolean', title: 'Enabled', default: false },
        reason: {
          type: 'string',
          title: 'Reason',
          'x-urm-required-if': { field: 'enabled', operator: '==', literal: true },
        },
      },
    };
    const submit = vi.fn();
    function Harness() {
      const [values, setValues] = useState<JsonObject>(() => initialFormValues(requirement));
      return (
        <form
          onSubmit={(event) => {
            event.preventDefault();
            if (!requiredFieldsPresent(requirement, values)) return;
            submit(values);
          }}
        >
          <SchemaForm
            schema={requirement}
            value={values}
            secretNames={[]}
            attempted
            onChange={setValues}
          />
          <button type="submit">Submit</button>
        </form>
      );
    }
    render(
      <I18nProvider>
        <Harness />
      </I18nProvider>,
    );
    expect(screen.getByRole('textbox', { name: 'Reason' })).toHaveAttribute(
      'aria-required',
      'false',
    );
    expect(screen.getByText('Reason')).toBeInTheDocument();
    expect(screen.queryByText('Обязательное поле')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(submit).toHaveBeenCalledTimes(1);
    await userEvent.click(screen.getByRole('checkbox', { name: 'Enabled' }));
    expect(screen.getByRole('textbox', { name: 'Reason' })).toHaveAttribute(
      'aria-required',
      'true',
    );
    expect(screen.getByText('Reason *')).toBeInTheDocument();
    expect(screen.getByText('Обязательное поле')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(submit).toHaveBeenCalledTimes(1);
    await userEvent.type(screen.getByRole('textbox', { name: 'Reason' }), 'why');
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(submit).toHaveBeenCalledTimes(2);
  });
  it('adds and edits a free list without secure-context UUID support', () => {
    vi.stubGlobal('crypto', {
      getRandomValues: globalThis.crypto.getRandomValues.bind(globalThis.crypto),
    });
    const change = vi.fn();
    function Harness() {
      const [values, setValues] = useState<JsonObject>({ hosts: [] });
      return (
        <SchemaForm
          schema={schema}
          value={values}
          onChange={(next) => {
            change(next);
            setValues(next);
          }}
          secretNames={[]}
          attempted={false}
        />
      );
    }
    render(
      <I18nProvider>
        <Harness />
      </I18nProvider>,
    );
    fireEvent.click(screen.getByRole('button', { name: 'Добавить строку' }));
    const first = screen.getByRole('textbox', { name: 'hosts 1' });
    fireEvent.change(first, { target: { value: 'directory.example.invalid' } });
    fireEvent.click(screen.getByRole('button', { name: 'Добавить строку' }));
    expect(screen.getByRole('textbox', { name: 'hosts 1' })).toBe(first);
    expect(screen.getByRole('textbox', { name: 'hosts 2' })).toHaveValue('');
    expect(change).toHaveBeenLastCalledWith({ hosts: ['directory.example.invalid', ''] });
  });
  it('keeps surviving free-list DOM rows and focus when an earlier row is removed', () => {
    function Harness() {
      const [values, setValues] = useState<JsonObject>({ list: ['first', 'second', 'third'] });
      return (
        <SchemaForm
          schema={{
            type: 'object',
            properties: { list: { type: 'array', title: 'List', items: { type: 'string' } } },
          }}
          value={values}
          onChange={setValues}
          secretNames={[]}
          attempted={false}
        />
      );
    }
    render(
      <I18nProvider>
        <Harness />
      </I18nProvider>,
    );
    const second = screen.getByRole('textbox', { name: 'List 2' });
    fireEvent.change(second, { target: { value: 'edited' } });
    expect(screen.getByRole('textbox', { name: 'List 2' })).toBe(second);
    second.focus();
    fireEvent.click(screen.getByRole('button', { name: 'Удалить строку 1' }));
    expect(screen.getByRole('textbox', { name: 'List 1' })).toBe(second);
    expect(second).toHaveFocus();
    expect(second).toHaveValue('edited');
  });
  it('keeps lossy numeric text local and vetoes native submission without rounded or stale answers', async () => {
    const submit = vi.fn();
    const change = vi.fn();
    function Harness() {
      const [values, setValues] = useState<JsonObject>({ count: 0, enabled: false });
      return (
        <form
          onSubmit={(event) => {
            event.preventDefault();
            submit(launchFormAnswers(values, schema));
          }}
        >
          <SchemaForm
            schema={{
              type: 'object',
              required: ['count', 'enabled'],
              properties: {
                count: { type: 'integer', title: 'Count' },
                price: { type: 'number', title: 'Price' },
                enabled: { type: 'boolean', title: 'Enabled' },
              },
            }}
            value={values}
            secretNames={[]}
            attempted={false}
            onChange={(next) => {
              change(next);
              setValues(next);
            }}
          />
          <button type="submit">Submit</button>
        </form>
      );
    }
    render(
      <I18nProvider>
        <Harness />
      </I18nProvider>,
    );
    const input = screen.getByRole<HTMLInputElement>('spinbutton', { name: 'Count' });
    expect(input.value).toBe('0');
    for (const raw of ['9007199254740993', '-9007199254740993']) {
      fireEvent.change(input, { target: { value: raw } });
      expect(input.value).toBe(raw);
      expect(input.validity.customError).toBe(true);
      expect(input.checkValidity()).toBe(false);
      expect(change).toHaveBeenLastCalledWith({ count: undefined, enabled: false });
      expect(screen.getByRole('alert')).toHaveTextContent('9007199254740991');
      await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
      expect(submit).not.toHaveBeenCalled();
    }
    for (const value of [Number.MIN_SAFE_INTEGER, Number.MAX_SAFE_INTEGER, 0]) {
      fireEvent.change(input, { target: { value: String(value) } });
      expect(input.checkValidity()).toBe(true);
      expect(screen.queryByRole('alert')).toBeNull();
      await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
      expect(submit).toHaveBeenLastCalledWith({ count: value, enabled: false });
    }
    fireEvent.change(screen.getByRole('spinbutton', { name: 'Price' }), {
      target: { value: '1.5' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    expect(submit).toHaveBeenLastCalledWith({ count: 0, enabled: false, price: 1.5 });
    submit.mockClear();
    const price = screen.getByRole<HTMLInputElement>('spinbutton', { name: 'Price' });
    for (const raw of ['9007199254740993', '0.10000000000000001']) {
      fireEvent.change(price, { target: { value: raw } });
      expect(price.value).toBe(raw);
      expect(price.validity.customError).toBe(true);
      expect(change).toHaveBeenLastCalledWith({ count: 0, enabled: false, price: undefined });
      expect(screen.getByRole('alert')).toHaveTextContent('без округления');
      await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
      expect(submit).not.toHaveBeenCalled();
    }
    for (const raw of ['0.1', '0.125', '1e3', '10000000000000000']) {
      fireEvent.change(price, { target: { value: raw } });
      expect(price.checkValidity()).toBe(true);
      expect(screen.queryByRole('alert')).toBeNull();
      await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
      expect(submit).toHaveBeenLastCalledWith({ count: 0, enabled: false, price: Number(raw) });
    }
  });
  it.each([false, true])(
    'submits required zero-cap lists as [] without schema defaults (enum=%s)',
    (enumList) => {
      const list = {
        type: 'array',
        title: 'List',
        items: { type: 'string', ...(enumList ? { enum: ['staff'] } : {}) },
        uniqueItems: true,
        minItems: 0,
        maxItems: 0,
      };
      const schema = { type: 'object', properties: { list }, required: ['list'] };
      const values = initialFormValues(schema);
      render(
        <I18nProvider>
          <SchemaForm
            schema={schema}
            value={values}
            onChange={vi.fn()}
            secretNames={[]}
            attempted
          />
        </I18nProvider>,
      );
      expect(values).toEqual({ list: [] });
      expect(missingFormFields(schema, values)).toEqual([]);
      expect(launchFormAnswers(values, schema)).toEqual({ list: [] });
      expect(requiredFieldsPresent(schema, values)).toBe(true);
      expect(list).not.toHaveProperty('default');
      expect(screen.queryByRole('alert')).toBeNull();
      expect(
        enumList
          ? screen.getByRole('checkbox', { name: 'staff' })
          : screen.getByRole('button', { name: 'Добавить строку' }),
      ).toBeDisabled();
    },
  );
  it('honors author order, empty required lists, free-list rows and the item cap', async () => {
    const onChange = vi.fn();
    const list = {
      type: 'array',
      title: 'List',
      items: { type: 'string' },
      uniqueItems: true,
      maxItems: 1,
    };
    const schema = {
      type: 'object',
      properties: { list, flag: { type: 'boolean', title: 'Flag' } },
      required: ['list'],
      'x-urm-order': ['flag', 'list'],
    };
    expect(requiredFieldsPresent(schema, { list: [] })).toBe(true);
    render(
      <I18nProvider>
        <SchemaForm
          schema={schema}
          value={{ list: ['staff'] }}
          onChange={onChange}
          secretNames={[]}
          attempted
        />
      </I18nProvider>,
    );
    expect(screen.getByRole('button', { name: 'Добавить строку' })).toBeDisabled();
    expect(screen.getByRole('textbox', { name: 'List 1' })).toHaveValue('staff');
    await userEvent.click(screen.getByRole('button', { name: 'Удалить строку 1' }));
    expect(onChange).toHaveBeenCalledWith({ list: [] });
    expect(screen.queryByText('Обязательное поле')).toBeNull();
  });
  it('renders array enum constraints as labeled checkboxes instead of accepting arbitrary text', async () => {
    const onChange = vi.fn();
    render(
      <I18nProvider>
        <SchemaForm
          schema={{
            type: 'object',
            properties: {
              groups: {
                title: 'Groups',
                type: 'array',
                items: {
                  type: 'string',
                  enum: ['staff', 'ops'],
                  'x-urm-enum-labels': ['Staff', 'Operations'],
                },
                uniqueItems: true,
                maxItems: 1,
              },
            },
          }}
          value={{ groups: [] }}
          onChange={onChange}
          secretNames={[]}
          attempted={false}
        />
      </I18nProvider>,
    );
    await userEvent.click(screen.getByRole('checkbox', { name: 'Staff' }));
    expect(onChange).toHaveBeenCalledWith({ groups: ['staff'] });
    expect(screen.queryByRole('textbox', { name: 'Groups' })).toBeNull();
  });
  it('lets nested fieldsets shrink and wraps long labels and descriptions', () => {
    const { container } = render(
      <I18nProvider>
        <SchemaForm
          schema={{
            type: 'object',
            properties: {
              config: {
                type: 'object',
                title: 'ОченьДлинноеИмяКонфигурации',
                properties: {
                  enabled: {
                    type: 'boolean',
                    title: 'Запись',
                    description: 'ДлинноеОписаниеБезПробелов',
                  },
                },
              },
            },
          }}
          value={{}}
          onChange={vi.fn()}
          secretNames={[]}
          attempted={false}
        />
      </I18nProvider>,
    );
    expect(container.querySelector('fieldset')).toHaveClass('min-w-0');
    expect(screen.getByText('ДлинноеОписаниеБезПробелов')).toHaveClass('[overflow-wrap:anywhere]');
    expect(screen.getByRole('checkbox', { name: 'Запись' }).closest('label')).toHaveClass(
      'items-start',
    );
  });
  it('does not pass empty enum literals as the reserved Radix placeholder value', () => {
    render(
      <I18nProvider>
        <SchemaForm
          schema={{
            type: 'object',
            properties: { choice: { title: 'Choice', type: 'string', enum: ['', 'one'] } },
          }}
          value={{ choice: '' }}
          onChange={vi.fn()}
          secretNames={[]}
          attempted={false}
        />
      </I18nProvider>,
    );
    expect(screen.getByRole('combobox', { name: 'Choice' })).toBeInTheDocument();
  });
  it('renders catalog email/date and secret-value controls without using secret references', () => {
    render(
      <I18nProvider>
        <SchemaForm
          schema={{
            type: 'object',
            properties: {
              email: { title: 'Email', type: 'string', format: 'email' },
              day: { title: 'Date', type: 'string', format: 'date' },
              password: { title: 'Password', type: 'string', format: 'password', writeOnly: true },
            },
          }}
          value={{}}
          onChange={vi.fn()}
          secretMode="value"
          secretNames={[]}
          attempted={false}
        />
      </I18nProvider>,
    );
    expect(screen.getByLabelText('Email')).toHaveAttribute('type', 'email');
    expect(screen.getByLabelText('Date')).toHaveAttribute('type', 'date');
    expect(screen.getByLabelText('Password')).toHaveAttribute('type', 'password');
    expect(screen.queryByRole('combobox', { name: 'Password' })).toBeNull();
  });

  it('keeps explicit secret-reference fields as references even in value mode', () => {
    render(
      <I18nProvider>
        <SchemaForm
          schema={schema}
          value={{}}
          onChange={vi.fn()}
          secretMode="value"
          secretNames={['ldap-bind']}
          attempted={false}
        />
      </I18nProvider>,
    );
    expect(screen.getByRole('combobox', { name: 'bind_password_ref' })).toBeInTheDocument();
  });

  it('does not permit unsupported external references', () => {
    expect(
      supportsSchema({
        type: 'object',
        properties: { token: { $ref: 'https://example.invalid/schema.json' } },
      }),
    ).toBe(false);
  });
  it('requires referenced secrets and host names before saving', () => {
    expect(requiredFieldsPresent(schema, {})).toBe(false);
    expect(requiredFieldsPresent(schema, { hosts: ['ldap.local'] })).toBe(false);
    expect(
      requiredFieldsPresent(schema, { hosts: ['ldap.local'], bind_password_ref: 'ldap-bind' }),
    ).toBe(true);
  });
  it('renders a reference selector, never a value input for secrets', () => {
    render(
      <I18nProvider>
        <SchemaForm
          schema={schema}
          value={{ hosts: ['ldap.local'] }}
          onChange={vi.fn()}
          attempted
          secretNames={['ldap-bind']}
        />
      </I18nProvider>,
    );
    expect(screen.getByRole('combobox', { name: 'bind_password_ref' })).toBeInTheDocument();
    expect(screen.getByText('Обязательное поле')).toBeInTheDocument();
    expect(screen.queryByRole('textbox', { name: 'bind_password_ref' })).toBeNull();
  });
  it('changes allow_writes only after explicit operator action', async () => {
    const onChange = vi.fn();
    render(
      <I18nProvider>
        <SchemaForm
          schema={schema}
          value={{ hosts: ['ldap.local'], bind_password_ref: 'ldap-bind', allow_writes: false }}
          onChange={onChange}
          attempted={false}
          secretNames={['ldap-bind']}
        />
      </I18nProvider>,
    );
    expect(screen.getByRole('checkbox', { name: 'allow_writes' })).not.toBeChecked();
    await userEvent.click(screen.getByRole('checkbox', { name: 'allow_writes' }));
    expect(onChange).toHaveBeenCalledWith({
      hosts: ['ldap.local'],
      bind_password_ref: 'ldap-bind',
      allow_writes: true,
    });
  });
  it('distinguishes an unset nullable boolean from false and sends booleans, not strings', async () => {
    const nullable = {
      type: 'object',
      properties: {
        user_create_enabled: {
          anyOf: [{ type: 'boolean' }, { type: 'null' }],
          default: null,
          title: 'Создавать учётные записи включёнными',
        },
        allow_writes: { type: 'boolean', default: false, title: 'Разрешить запись' },
      },
    };
    expect(withDefaults(nullable, {})).toEqual({
      user_create_enabled: null,
      allow_writes: false,
    });
    const change = vi.fn();
    function Harness() {
      const [value, setValue] = useState<JsonObject>(() => withDefaults(nullable, {}));
      return (
        <SchemaForm
          schema={nullable}
          value={value}
          secretNames={[]}
          attempted={false}
          onChange={(next) => {
            change(next);
            setValue(next);
          }}
        />
      );
    }
    render(
      <I18nProvider>
        <Harness />
      </I18nProvider>,
    );
    const title = 'Создавать учётные записи включёнными';
    expect(screen.getByRole('combobox', { name: title })).toHaveTextContent('Не задано');
    expect(screen.getByRole('checkbox', { name: 'Разрешить запись' })).toBeInTheDocument();
    await userEvent.click(screen.getByRole('combobox', { name: title }));
    await userEvent.click(screen.getByRole('option', { name: 'Нет' }));
    expect((change.mock.calls.at(-1)?.[0] as JsonObject).user_create_enabled).toBe(false);
    await userEvent.click(screen.getByRole('combobox', { name: title }));
    await userEvent.click(screen.getByRole('option', { name: 'Да' }));
    expect((change.mock.calls.at(-1)?.[0] as JsonObject).user_create_enabled).toBe(true);
    await userEvent.click(screen.getByRole('combobox', { name: title }));
    await userEvent.click(screen.getByRole('option', { name: 'Не задано' }));
    expect((change.mock.calls.at(-1)?.[0] as JsonObject).user_create_enabled).toBeUndefined();
    expect(screen.getByRole('combobox', { name: title })).toHaveTextContent('Не задано');
  });
  it('orders properties without x-urm-order so connection fields precede arrays and boolean toggles come last', () => {
    const unordered = {
      type: 'object',
      required: ['dialect', 'mode', 'hosts', 'base_dn', 'bind_dn', 'bind_password_ref'],
      properties: {
        allow_writes: { type: 'boolean', default: false, title: 'Разрешить запись' },
        base_dn: { type: 'string', title: 'Базовый DN' },
        bind_dn: { type: 'string', title: 'Bind DN' },
        bind_password_ref: { type: 'string', format: 'urm-secret-ref', title: 'Секрет' },
        ca_certificate_pem: {
          anyOf: [{ type: 'string' }, { type: 'null' }],
          default: null,
          title: 'CA PEM',
        },
        dialect: { type: 'string', enum: ['active_directory', 'openldap'], title: 'Диалект' },
        hosts: { type: 'array', items: { type: 'string' }, title: 'Серверы' },
        mode: { type: 'string', enum: ['ldaps', 'starttls'], title: 'Шифрование' },
        port: { type: 'integer', default: 636, title: 'Порт' },
        user_filter: {
          anyOf: [{ type: 'string' }, { type: 'null' }],
          default: null,
          title: 'Фильтр',
        },
      },
    };
    const { container } = render(
      <I18nProvider>
        <SchemaForm
          schema={unordered}
          value={{}}
          onChange={vi.fn()}
          secretNames={[]}
          attempted={false}
        />
      </I18nProvider>,
    );
    const fieldOrder = Array.from(container.querySelectorAll('[data-form-field]')).map((el) =>
      el.getAttribute('data-form-field'),
    );
    expect(fieldOrder).toEqual([
      'dialect',
      'mode',
      'hosts',
      'port',
      'base_dn',
      'bind_dn',
      'bind_password_ref',
      'user_filter',
      'ca_certificate_pem',
      'allow_writes',
    ]);
  });
  it('renders an inline plus button for secret fields and opens the secret creation dialog', async () => {
    render(
      <I18nProvider>
        <SchemaForm
          schema={{
            type: 'object',
            properties: {
              secret: { type: 'string', format: 'urm-secret-ref', title: 'Пароль подключения' },
            },
          }}
          value={{}}
          onChange={vi.fn()}
          secretNames={[]}
          attempted={false}
        />
      </I18nProvider>,
    );

    const plusButton = screen.getByRole('button', { name: 'Создать секрет' });
    expect(plusButton).toBeInTheDocument();
    fireEvent.click(plusButton);

    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(screen.getByRole('heading', { name: 'Новый секрет' })).toBeInTheDocument();
    expect(screen.getByPlaceholderText('ldap-bind-password')).toBeInTheDocument();
  });

  it('renders a declared multiline field as a textarea and computes its template', () => {
    render(
      <I18nProvider>
        <SchemaForm
          schema={{
            type: 'object',
            title: 'Уведомление',
            required: ['given_name', 'notify_body'],
            additionalProperties: false,
            'x-urm-order': ['given_name', 'notify_body'],
            properties: {
              given_name: { type: 'string', title: 'Имя' },
              notify_body: {
                type: 'string',
                title: 'Текст уведомления',
                'x-urm-multiline': true,
                'x-urm-compute': 'Здравствуйте, {{ given_name }}!\n\nДоступ открыт.',
              },
            },
          }}
          value={{ given_name: 'Иван' }}
          onChange={vi.fn()}
          secretNames={[]}
          attempted={false}
        />
      </I18nProvider>,
    );

    const body = screen.getByLabelText('Текст уведомления');
    expect(body.tagName).toBe('TEXTAREA');
    expect(body).toHaveValue('Здравствуйте, Иван!\n\nДоступ открыт.');
  });

  it('keeps locked values through computed callbacks and edits', async () => {
    const change = vi.fn();
    function Form() {
      const [value, setValue] = useState<JsonObject>({ identity: 'original', note: '' });
      return (
        <SchemaForm
          schema={{
            type: 'object',
            properties: {
              identity: { type: 'string', title: 'Identity', 'x-urm-compute': 'changed' },
              note: { type: 'string', title: 'Note' },
              summary: { type: 'string', title: 'Summary', 'x-urm-compute': '{{ identity }}' },
            },
          }}
          value={value}
          lockedValues={{ identity: 'original' }}
          onChange={(next) => {
            change(next);
            setValue(next);
          }}
          secretNames={[]}
          attempted={false}
        />
      );
    }
    render(
      <I18nProvider>
        <Form />
      </I18nProvider>,
    );
    expect(screen.queryByLabelText('Identity')).toBeNull();
    expect(screen.getByLabelText('Summary')).toHaveValue('original');
    await userEvent.type(screen.getByLabelText('Note'), 'edited');
    expect(change).toHaveBeenLastCalledWith(
      expect.objectContaining({ identity: 'original', note: 'edited', summary: 'original' }),
    );
  });
});
