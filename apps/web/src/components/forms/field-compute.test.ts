import { describe, expect, it } from 'vitest';
import { applyComputedDefaults, computeFieldValue } from './field-compute';

describe('computed launch-form defaults', () => {
  it('derives a login-like value from name fields with worker-compatible filters', () => {
    expect(
      computeFieldValue(
        '{{ given_name | translit | first | lower }}.{{ surname | translit | lower }}',
        {
          given_name: 'Пётр',
          surname: 'Иванов',
        },
      ),
    ).toBe('p.ivanov');
    expect(
      computeFieldValue('{{ surname | slug }}@{{ mail_domain }}', {
        surname: 'Иванов',
        mail_domain: 'example.org',
      }),
    ).toBe('ivanov@example.org');
  });

  it('leaves the default empty while an input is missing or a secret is referenced', () => {
    expect(computeFieldValue('{{ name | lower }}@x', {})).toBeUndefined();
    expect(computeFieldValue('{{ token }}', { token: 'x' }, new Set(['token']))).toBeUndefined();
    expect(computeFieldValue('{{ name | unknown }}', { name: 'x' })).toBeUndefined();
  });

  it('fills an empty field, keeps a manual value and honours an override', () => {
    const schema = {
      type: 'object',
      properties: {
        given_name: { type: 'string' },
        surname: { type: 'string' },
        login: { type: 'string', 'x-urm-compute': '{{ given_name | first }}{{ surname }}' },
        mail_domain: { type: 'string' },
        mail: { type: 'string', 'x-urm-compute': '{{ login }}@{{ mail_domain }}' },
      },
    };
    expect(
      applyComputedDefaults(
        schema,
        { given_name: 'p', surname: 'ivanov', mail_domain: 'example.org' },
        new Set(),
      ),
    ).toEqual({
      given_name: 'p',
      surname: 'ivanov',
      mail_domain: 'example.org',
      login: 'pivanov',
      mail: 'pivanov@example.org',
    });
    // Re-computes chained fields when an input changes
    expect(
      applyComputedDefaults(
        schema,
        {
          given_name: 'i',
          surname: 'petrov',
          mail_domain: 'example.org',
          login: 'pivanov',
          mail: 'pivanov@example.org',
        },
        new Set(),
      ),
    ).toEqual({
      given_name: 'i',
      surname: 'petrov',
      mail_domain: 'example.org',
      login: 'ipetrov',
      mail: 'ipetrov@example.org',
    });
    // Preserves manual override
    expect(
      applyComputedDefaults(
        schema,
        { given_name: 'p', surname: 'ivanov', mail_domain: 'example.org', login: 'custom' },
        new Set(['login']),
      ).login,
    ).toBe('custom');
    // Clears computed field when dependencies are missing
    expect(
      applyComputedDefaults(schema, { surname: 'ivanov', login: 'old' }, new Set()).login,
    ).toBe('');
  });
});
