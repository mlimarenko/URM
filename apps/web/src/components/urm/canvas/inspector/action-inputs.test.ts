import { describe, expect, it } from 'vitest';
import type { ActionDefinition } from '@/api';
import { actionDefaults, actionInputsProjection } from './action-inputs';

/** `source` as the plugin manifest declares it: the source configuration object. */
const ldapSource = {
  $ref: '#/$defs/LdapConfig',
};

const schema = {
  type: 'object',
  required: ['source', 'login'],
  properties: {
    source: ldapSource,
    login: { type: 'string', title: 'login' },
    password: { type: 'string', format: 'urm-secret-ref' },
  },
  $defs: {
    LdapConfig: {
      type: 'object',
      required: ['host'],
      properties: { host: { type: 'string' }, mode: { type: 'string' } },
    },
  },
};

function definition(inputs_schema: unknown): ActionDefinition {
  return {
    name: 'directory.create_user',
    package: 'urm-directory-ldap',
    ...mockPluginIdentity,
    form_check: false,
    provider_kinds: ['directory.ldap'],
    inputs_schema,
    outputs_schema: { type: 'object', properties: {} },
    undo: null,
  };
}

describe('actionInputsProjection', () => {
  it('projects the reserved source object to a string authoring field', () => {
    const projection = actionInputsProjection(definition(schema));
    expect(projection.sourceAuthoring).toBe(true);
    const properties = projection.schema?.properties as Record<string, unknown>;
    expect(properties.source).toEqual({ type: 'string' });
    expect(properties.login).toEqual({ type: 'string', title: 'login' });
  });

  it('drops the reserved source from required in the authored schema', () => {
    const projection = actionInputsProjection(definition(schema));
    expect(projection.schema?.required).toEqual(['login']);
  });

  it('uses the same binding authoring control when source is already a string', () => {
    const inline = {
      type: 'object',
      properties: { source: { type: 'string' }, login: { type: 'string' } },
    };
    const projection = actionInputsProjection(definition(inline));
    expect(projection.sourceAuthoring).toBe(true);
    expect(projection.schema?.properties).toEqual(inline.properties);
  });

  it('leaves an action without a source input untouched', () => {
    const noSource = { type: 'object', properties: { login: { type: 'string' } } };
    const projection = actionInputsProjection(definition(noSource));
    expect(projection.sourceAuthoring).toBe(false);
    expect(projection.schema).toEqual(noSource);
  });

  it('reports an unrenderable schema as null', () => {
    expect(actionInputsProjection(definition(undefined)).schema).toBeNull();
    expect(actionInputsProjection(undefined).schema).toBeNull();
  });
});

describe('actionDefaults', () => {
  it('drops an old source when the chosen action does not declare it', () => {
    const selected = definition({
      type: 'object',
      properties: { delay: { type: 'integer', default: 1 } },
    });
    expect(actionDefaults(selected, { source: 'ldap-branch' })).toEqual({ delay: 1 });
  });
  it('never seeds a source configuration object for a new action', () => {
    const seeded = actionDefaults(definition(schema), {});
    expect(seeded).not.toHaveProperty('source');
    expect(seeded.login).toBeUndefined();
  });

  it('preserves an existing string source binding', () => {
    const seeded = actionDefaults(definition(schema), { source: 'ldap-branch' });
    expect(seeded.source).toBe('ldap-branch');
  });

  it('preserves an existing template binding', () => {
    const seeded = actionDefaults(definition(schema), { source: '{{ form.directory }}' });
    expect(seeded.source).toBe('{{ form.directory }}');
  });

  it('discards a materialised source configuration from existing inputs', () => {
    const seeded = actionDefaults(definition(schema), {
      source: { host: 'ldap.local', mode: 'ldaps' },
    });
    expect(seeded).not.toHaveProperty('source');
  });

  it('maps schema defaults that are not the reserved source', () => {
    const withDefault = {
      type: 'object',
      properties: {
        source: ldapSource,
        mode: { type: 'string', default: 'ldaps' },
      },
    };
    expect(actionDefaults(definition(withDefault), {}).mode).toBe('ldaps');
  });
});
import { mockPluginIdentity } from '@/mocks/db';
