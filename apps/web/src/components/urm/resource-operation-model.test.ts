import { describe, expect, it } from 'vitest';
import type {
  ResourceDestination,
  ResourceObject,
  ResourceOperationSpec,
  ResourceTarget,
  ResourceTypeSpec,
} from '@/api';
import { buildResourceOperationRequest, resourceOperationFields } from './resource-operation-model';

const secret = (name: string) => `secret://${name}`;

const target: ResourceTarget = {
  kind: 'object',
  ref: { source_id: 'source-id', resource_type: 'user', external_id: 'immutable' },
};
const operation: ResourceOperationSpec = {
  name: 'edit',
  action: 'edit',
  permission: 'sources.manage',
  target: 'object',
  effect: 'write',
  idempotency: 'safe',
  guarantee: 'observed_precondition',
  managed_by: 'resource',
  attributes: ['title', 'groups'],
  expectation_attributes: ['marker'],
  secret_attributes: [],
  security_attributes: [],
  destination: 'none',
  destination_effect: 'none',
};
const type: ResourceTypeSpec = {
  name: 'user',
  title: 'User',
  identity_attribute: 'id',
  read: { list: true, get: true, search: false },
  operations: [operation],
  attributes: [
    {
      name: 'title',
      title: 'Title',
      value_type: 'string',
      nullable: true,
      mutable: true,
      visibility: 'public',
      mutation_class: 'ordinary',
    },
    {
      name: 'groups',
      title: 'Groups',
      value_type: 'string_list',
      nullable: false,
      mutable: true,
      visibility: 'public',
      mutation_class: 'ordinary',
    },
    {
      name: 'marker',
      title: 'Marker',
      value_type: 'string',
      nullable: true,
      mutable: false,
      visibility: 'public',
      mutation_class: 'ordinary',
    },
  ],
};
const observed: ResourceObject = {
  ref: target.ref,
  attributes: { title: null, groups: ['old'] },
  version: 'v1',
  redacted_fields: [],
  unavailable_fields: [],
  supported_operations: ['edit'],
  freshness: { origin: 'live', observed_at: '2026-01-01T00:00:00Z', expires_at: null },
};

describe('resource operation request', () => {
  it('distinguishes absent and null baseline and sends only chosen empty list', () => {
    expect(
      buildResourceOperationRequest(type, operation, target, { groups: [] }, observed),
    ).toEqual({
      target,
      operation: 'edit',
      required_guarantee: 'observed_precondition',
      values: { groups: [] },
      preconditions: {
        version: null,
        expectations: { groups: { kind: 'present', value: ['old'] }, marker: { kind: 'absent' } },
      },
      destination: null,
    });
    expect(
      buildResourceOperationRequest(type, operation, target, { title: null }, observed)
        .preconditions?.expectations?.title,
    ).toEqual({ kind: 'present', value: null });
  });
  it('rejects unavailable baseline and mismatched observation', () => {
    expect(() =>
      buildResourceOperationRequest(
        type,
        operation,
        target,
        { groups: [] },
        { ...observed, unavailable_fields: ['groups'] },
      ),
    ).toThrow('unavailable');
    expect(() =>
      buildResourceOperationRequest(
        type,
        operation,
        target,
        { groups: [] },
        { ...observed, ref: { ...observed.ref, external_id: 'other' } },
      ),
    ).toThrow('identity_mismatch');
  });
  it('requires atomic version and never creates expectations for atomic requests', () => {
    const atomic = { ...operation, guarantee: 'backend_atomic' as const };
    expect(
      buildResourceOperationRequest(type, atomic, target, { groups: [] }, observed).preconditions,
    ).toEqual({ version: 'v1', expectations: {} });
    expect(() =>
      buildResourceOperationRequest(
        type,
        atomic,
        target,
        { groups: [] },
        { ...observed, version: null },
      ),
    ).toThrow('conflict');
  });
  it('sends the observed version for an observed write', () => {
    const observedWrite = { ...operation, guarantee: 'observed_write' as const };
    expect(
      buildResourceOperationRequest(type, observedWrite, target, { groups: [] }, observed)
        .preconditions,
    ).toEqual({ version: 'v1', expectations: {} });
    expect(() =>
      buildResourceOperationRequest(
        type,
        observedWrite,
        target,
        { groups: [] },
        { ...observed, version: null },
      ),
    ).toThrow('conflict');
  });
  it.each(['unavailable_fields', 'redacted_fields'] as const)(
    'rejects an atomic public write when its observation marks the field in %s',
    (field) => {
      const atomic = { ...operation, guarantee: 'backend_atomic' as const };
      expect(() =>
        buildResourceOperationRequest(
          type,
          atomic,
          target,
          { groups: [] },
          {
            ...observed,
            [field]: ['groups'],
          },
        ),
      ).toThrow('unavailable');
    },
  );
  it('accepts available given_names with the observed atomic version', () => {
    const atomic = {
      ...operation,
      guarantee: 'backend_atomic' as const,
      attributes: ['given_names'],
    };
    const user = {
      ...type,
      operations: [atomic],
      attributes: [
        {
          name: 'given_names',
          title: 'Given names',
          value_type: 'string_list' as const,
          nullable: false,
          mutable: true,
          visibility: 'public' as const,
          mutation_class: 'ordinary' as const,
        },
      ],
    };
    expect(
      buildResourceOperationRequest(
        user,
        atomic,
        target,
        { given_names: ['New'] },
        {
          ...observed,
          attributes: { given_names: ['Old'] },
          unavailable_fields: ['description'],
        },
      ),
    ).toMatchObject({ values: { given_names: ['New'] }, preconditions: { version: 'v1' } });
  });
  it('rejects access-managed and protected fields', () => {
    expect(() =>
      buildResourceOperationRequest(
        type,
        { ...operation, managed_by: 'access' },
        target,
        {},
        observed,
      ),
    ).toThrow('unsupported');
    const protectedType = {
      ...type,
      attributes: type.attributes.map((attribute) =>
        attribute.name === 'groups'
          ? { ...attribute, mutation_class: 'protected' as const }
          : attribute,
      ),
    };
    expect(() =>
      buildResourceOperationRequest(protectedType, operation, target, { groups: [] }, observed),
    ).toThrow('invalid_request');
  });
  it('accepts only opaque secret references and preserves collection identity without an external id', () => {
    const create: ResourceOperationSpec = {
      ...operation,
      name: 'create',
      target: 'collection',
      effect: 'create',
      guarantee: 'create',
      attributes: ['password'],
      expectation_attributes: [],
    };
    const collection: ResourceTarget = {
      kind: 'collection',
      ref: { source_id: 'source-id', resource_type: 'user' },
    };
    const creationType: ResourceTypeSpec = {
      ...type,
      operations: [create],
      attributes: [
        {
          name: 'password',
          title: 'Password',
          value_type: 'string',
          nullable: true,
          mutable: true,
          visibility: 'secret',
          mutation_class: 'protected',
        },
      ],
    };
    expect(
      buildResourceOperationRequest(creationType, create, collection, { password: 'vault-entry' }),
    ).toMatchObject({
      target: collection,
      values: { password: secret('vault-entry') },
      preconditions: { version: null, expectations: {} },
    });
    expect(() =>
      buildResourceOperationRequest(creationType, create, collection, {
        password: secret('vault-entry'),
      }),
    ).toThrow('invalid_secret');
    expect(() =>
      buildResourceOperationRequest(creationType, create, collection, { password: null }),
    ).toThrow('invalid_secret');
  });

  const accountType: ResourceTypeSpec = {
    ...type,
    operations: [{ ...operation, name: 'state', guarantee: 'backend_atomic' as const }],
    attributes: [
      ...type.attributes,
      {
        name: 'enabled',
        title: 'Enabled',
        value_type: 'boolean',
        nullable: false,
        mutable: true,
        visibility: 'public',
        mutation_class: 'security',
      },
      {
        name: 'lock_reason',
        title: 'Lock reason',
        value_type: 'string',
        nullable: false,
        mutable: true,
        visibility: 'public',
        mutation_class: 'security',
      },
    ],
  };

  it('accepts a declared security attribute only through security_attributes', () => {
    const state: ResourceOperationSpec = {
      ...operation,
      name: 'state',
      guarantee: 'backend_atomic',
      attributes: [],
      expectation_attributes: [],
      security_attributes: ['enabled'],
    };
    const withState: ResourceTypeSpec = {
      ...accountType,
      operations: [state],
    };
    expect(
      buildResourceOperationRequest(withState, state, target, { enabled: false }, observed),
    ).toMatchObject({ values: { enabled: false } });
    expect(() =>
      buildResourceOperationRequest(withState, state, target, { enabled: 'false' }, observed),
    ).toThrow('invalid_request');
    expect(() =>
      buildResourceOperationRequest(
        withState,
        state,
        target,
        { enabled: secret('vault-entry') },
        observed,
      ),
    ).toThrow('invalid_request');
    const spoof: ResourceOperationSpec = {
      ...state,
      attributes: ['enabled'],
      security_attributes: [],
    };
    expect(() =>
      buildResourceOperationRequest(
        { ...accountType, operations: [spoof] },
        spoof,
        target,
        {
          enabled: false,
        },
        observed,
      ),
    ).toThrow('invalid_request');
    expect(
      resourceOperationFields(withState, state).map((field) => [
        field.attribute.name,
        field.channel,
      ]),
    ).toEqual([['enabled', 'security']]);
  });

  it.each(['unavailable_fields', 'redacted_fields'] as const)(
    'rejects a public security write marked in %s',
    (field) => {
      const state: ResourceOperationSpec = {
        ...operation,
        name: 'state',
        guarantee: 'backend_atomic',
        attributes: [],
        expectation_attributes: [],
        security_attributes: ['enabled'],
      };
      expect(() =>
        buildResourceOperationRequest(
          { ...accountType, operations: [state] },
          state,
          target,
          { enabled: false },
          { ...observed, [field]: ['enabled'] },
        ),
      ).toThrow('unavailable');
    },
  );

  it('keeps credentials out of the generic and security channels', () => {
    const credentialType: ResourceTypeSpec = {
      ...accountType,
      attributes: [
        ...accountType.attributes,
        {
          name: 'credential',
          title: 'Credential',
          value_type: 'string',
          nullable: false,
          mutable: true,
          visibility: 'secret',
          mutation_class: 'protected',
        },
      ],
    };
    const reset: ResourceOperationSpec = {
      ...operation,
      name: 'state',
      guarantee: 'backend_atomic',
      attributes: [],
      expectation_attributes: [],
      secret_attributes: ['credential'],
    };
    const withReset: ResourceTypeSpec = { ...credentialType, operations: [reset] };
    const request = buildResourceOperationRequest(
      withReset,
      reset,
      target,
      { credential: 'vault-entry' },
      { ...observed, redacted_fields: ['credential'] },
    );
    expect(request.values).toEqual({ credential: secret('vault-entry') });
    expect(() =>
      buildResourceOperationRequest(
        withReset,
        reset,
        target,
        { credential: secret('vault-entry') },
        observed,
      ),
    ).toThrow('invalid_secret');
    expect(() =>
      buildResourceOperationRequest(withReset, reset, target, { credential: 42 }, observed),
    ).toThrow('invalid_secret');
    const generic: ResourceOperationSpec = {
      ...reset,
      attributes: ['credential'],
      secret_attributes: [],
    };
    expect(resourceOperationFields({ ...credentialType, operations: [generic] }, generic)).toEqual(
      [],
    );
    expect(() =>
      buildResourceOperationRequest(
        { ...credentialType, operations: [generic] },
        generic,
        target,
        { credential: 'vault-entry' },
        observed,
      ),
    ).toThrow('invalid_request');
  });

  it.each(['ordinary', 'security'] as const)(
    'does not expose security attributes through a create %s channel',
    (channel) => {
      const create: ResourceOperationSpec = {
        ...operation,
        name: 'create',
        target: 'collection',
        effect: 'create',
        guarantee: 'create',
        attributes: channel === 'ordinary' ? ['enabled'] : [],
        security_attributes: channel === 'security' ? ['enabled'] : [],
        expectation_attributes: [],
      };
      const withCreate: ResourceTypeSpec = { ...accountType, operations: [create] };
      expect(resourceOperationFields(withCreate, create)).toEqual([]);
      expect(() =>
        buildResourceOperationRequest(
          withCreate,
          create,
          { kind: 'collection', ref: { source_id: 'source-id', resource_type: withCreate.name } },
          { enabled: false },
        ),
      ).toThrow('invalid_request');
    },
  );

  it('does not expose an observed-precondition security write', () => {
    const state: ResourceOperationSpec = {
      ...operation,
      name: 'state',
      attributes: [],
      security_attributes: ['enabled'],
      expectation_attributes: [],
    };
    const withState: ResourceTypeSpec = { ...accountType, operations: [state] };
    expect(resourceOperationFields(withState, state)).toEqual([]);
    expect(() =>
      buildResourceOperationRequest(withState, state, target, { enabled: false }, observed),
    ).toThrow('invalid_request');
  });

  const destination: ResourceDestination = {
    parent: { source_id: 'source-id', resource_type: 'group', external_id: 'container' },
    name: 'renamed',
  };
  const move: ResourceOperationSpec = {
    ...operation,
    name: 'move',
    guarantee: 'backend_atomic',
    attributes: [],
    expectation_attributes: [],
    destination: 'required',
    destination_effect: 'none',
  };
  const movingType: ResourceTypeSpec = { ...type, operations: [move] };

  it('freezes a required destination in the request and refuses a missing one', () => {
    expect(
      buildResourceOperationRequest(movingType, move, target, {}, observed, destination),
    ).toMatchObject({ destination });
    expect(() => buildResourceOperationRequest(movingType, move, target, {}, observed)).toThrow(
      'invalid_request',
    );
    expect(() =>
      buildResourceOperationRequest(movingType, move, target, {}, observed, {
        ...destination,
        name: '   ',
      }),
    ).toThrow('invalid_request');
    expect(() =>
      buildResourceOperationRequest(movingType, move, target, {}, observed, {
        ...destination,
        name: 'n'.repeat(2049),
      }),
    ).toThrow('invalid_request');
  });

  it('refuses a cross-source parent and a destination the operation never declares', () => {
    expect(() =>
      buildResourceOperationRequest(movingType, move, target, {}, observed, {
        ...destination,
        parent: { ...destination.parent, source_id: 'other-source' },
      }),
    ).toThrow('identity_mismatch');
    expect(() =>
      buildResourceOperationRequest(type, operation, target, {}, observed, destination),
    ).toThrow('invalid_request');
    expect(
      buildResourceOperationRequest(type, operation, target, { groups: [] }, observed),
    ).toMatchObject({ destination: null });
  });

  it('requires one supplied value for a write that declares writable names', () => {
    expect(() => buildResourceOperationRequest(type, operation, target, {}, observed)).toThrow(
      'invalid_request',
    );
    // A value equal to the observation is still a supplied field.
    expect(
      buildResourceOperationRequest(type, operation, target, { groups: ['old'] }, observed),
    ).toMatchObject({ values: { groups: ['old'] } });

    const reset: ResourceOperationSpec = {
      ...operation,
      name: 'reset',
      guarantee: 'backend_atomic',
      attributes: [],
      expectation_attributes: [],
      secret_attributes: ['password'],
    };
    const resetType: ResourceTypeSpec = {
      ...type,
      operations: [reset],
      attributes: [
        {
          name: 'password',
          title: 'Password',
          value_type: 'string',
          nullable: false,
          mutable: true,
          visibility: 'secret',
          mutation_class: 'protected',
        },
      ],
    };
    expect(() => buildResourceOperationRequest(resetType, reset, target, {}, observed)).toThrow(
      'invalid_request',
    );
    expect(
      buildResourceOperationRequest(
        resetType,
        reset,
        target,
        { password: 'vault-entry' },
        observed,
      ),
    ).toMatchObject({ values: { password: secret('vault-entry') } });
  });

  it('keeps a zero-value destination-only write valid with no declared writable names', () => {
    expect(resourceOperationFields(movingType, move)).toEqual([]);
    expect(
      buildResourceOperationRequest(movingType, move, target, {}, observed, destination),
    ).toMatchObject({ values: {}, destination });
  });
});
