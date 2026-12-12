import { describe, expect, it } from 'vitest';
import type { ResourceAttributeSpec, ResourceOperationSpec, ResourceTypeSpec } from '@/api';
import {
  destinationGrantChoices,
  destinationGrant,
  grantKey,
  grantSelector,
  targetAttributeChoices,
  targetGrantChoices,
  targetGrant,
} from './resource-grant-model';

const principal = '00000000-0000-4000-8000-000000000001';

const attribute = (
  name: string,
  mutable = true,
  extra: Partial<ResourceAttributeSpec> = {},
): ResourceAttributeSpec => ({
  name,
  title: name,
  value_type: 'string',
  nullable: false,
  mutable,
  visibility: 'public',
  mutation_class: 'ordinary',
  ...extra,
});

const operation = (overrides: Partial<ResourceOperationSpec>): ResourceOperationSpec => ({
  name: 'update',
  action: 'fixture.update',
  permission: 'sources.manage',
  target: 'object',
  effect: 'write',
  idempotency: 'safe',
  guarantee: 'observed_precondition',
  managed_by: 'resource',
  attributes: [],
  expectation_attributes: [],
  secret_attributes: [],
  security_attributes: [],
  destination: 'none',
  destination_effect: 'none',
  ...overrides,
});

const userOps: ResourceOperationSpec[] = [
  operation({ name: 'update', attributes: ['title', 'immutable'] }),
  operation({
    name: 'profile',
    guarantee: 'backend_atomic',
    attributes: ['title'],
    secret_attributes: ['password'],
    security_attributes: ['enabled'],
  }),
  operation({
    name: 'create',
    target: 'collection',
    effect: 'create',
    guarantee: 'create',
    attributes: ['title'],
  }),
  operation({ name: 'move', guarantee: 'backend_atomic', destination: 'required' }),
  operation({
    name: 'grant',
    action: 'access.grant',
    effect: 'access',
    guarantee: 'access_owner',
    managed_by: 'access',
  }),
];

const user: ResourceTypeSpec = {
  name: 'user',
  title: 'User',
  identity_attribute: 'id',
  read: { list: true, get: true, search: false },
  operations: userOps,
  attributes: [
    attribute('title'),
    attribute('immutable', false),
    attribute('password', true, {
      visibility: 'secret',
      mutation_class: 'protected',
    }),
    attribute('enabled', true, { mutation_class: 'security' }),
  ],
};

const group: ResourceTypeSpec = {
  name: 'group',
  title: 'Group',
  identity_attribute: 'id',
  read: { list: true, get: true, search: false },
  operations: [
    operation({ name: 'update' }),
    operation({
      name: 'grant',
      action: 'access.adopt',
      effect: 'access',
      guarantee: 'access_owner',
      managed_by: 'access',
    }),
  ],
  attributes: [attribute('title')],
};

const ou: ResourceTypeSpec = {
  name: 'ou',
  title: 'OU',
  identity_attribute: 'id',
  read: { list: true, get: false, search: false },
  operations: [],
  attributes: [attribute('title')],
};

const types = [user, group, ou];

describe('resource grant choices', () => {
  it('offers distinct narrow and explicit collection reference keys', () => {
    const choices = targetGrantChoices(types).filter(
      (entry) => entry.resource_type === 'user' && entry.operation === 'access.grant',
    );
    expect(choices.map((choice) => choice.target)).toEqual(['object', 'collection']);
    const collection = choices.find((choice) => choice.target === 'collection');
    if (!collection) throw new Error('collection choice missing');
    const grant = targetGrant(principal, collection, 'collection', [], []);
    expect(grant).toMatchObject({ target: 'collection', external_ids: [], attributes: [] });
    expect(grantSelector(grant)).toMatchObject({ target: 'collection', operation: 'access.grant' });
    expect(() => targetGrant(principal, collection, 'collection', ['id'], [])).toThrow();
  });
  it('takes target attributes from all declared writable channels only', () => {
    const profile = userOps.find((entry) => entry.name === 'profile');
    if (!profile) throw new Error('profile fixture missing');
    expect(targetAttributeChoices(user, profile)).toEqual(['title', 'password', 'enabled']);

    const update = userOps.find((entry) => entry.name === 'update');
    if (!update) throw new Error('update fixture missing');
    expect(targetAttributeChoices(user, update)).toEqual(['title']);
  });

  it('keeps resource, access-owned and reference-only keys lawful', () => {
    const choices = targetGrantChoices(types);
    const find = (resourceType: string, operation: string) =>
      choices.find(
        (entry) => entry.resource_type === resourceType && entry.operation === operation,
      );

    expect(find('user', 'update')).toMatchObject({
      target: 'object',
      attributes: ['title'],
      reference: false,
    });
    expect(find('user', 'create')).toMatchObject({
      target: 'collection',
      attributes: ['title'],
    });
    expect(find('user', 'grant')).toMatchObject({
      target: 'object',
      attributes: [],
      reference: false,
    });
    expect(find('user', 'access.grant')).toMatchObject({
      target: 'object',
      attributes: [],
      reference: true,
    });
    expect(find('group', 'access.adopt')).toMatchObject({
      target: 'object',
      attributes: [],
      reference: true,
    });
    expect(find('ou', 'access.grant')).toBeUndefined();
    expect(
      choices.some((entry) => entry.resource_type === 'user' && entry.operation === 'immutable'),
    ).toBe(false);
  });

  it('binds destination keys to the operation and readable container types', () => {
    const choices = destinationGrantChoices(types);
    const move = choices.find(
      (entry) => entry.resource_type === 'user' && entry.operation === 'move',
    );
    expect(move?.containers).toEqual(['user', 'group']);

    if (!move) throw new Error('move destination fixture missing');
    expect(destinationGrant(principal, move, 'user', ['user-parent'])).toMatchObject({
      scope: 'destination',
      target: 'object',
      container_type: 'user',
      attributes: [],
    });
    expect(() => destinationGrant(principal, move, 'ou', ['ou-1'])).toThrow('invalid_request');
    expect(() => destinationGrant(principal, move, 'group', [])).toThrow('invalid_request');
  });
});

describe('resource grant drafts', () => {
  it('round-trips target and destination keys and strips arrays from the selector', () => {
    const targetChoice = targetGrantChoices(types).find(
      (entry) => entry.resource_type === 'user' && entry.operation === 'create',
    );
    const destinationChoice = destinationGrantChoices(types).find(
      (entry) => entry.resource_type === 'user' && entry.operation === 'move',
    );
    if (!targetChoice || !destinationChoice) throw new Error('fixtures missing');

    const target = targetGrant(principal, targetChoice, 'collection', [], ['title']);
    const destination = destinationGrant(principal, destinationChoice, 'group', ['group-1']);

    expect(target).toMatchObject({
      scope: 'target',
      target: 'collection',
      container_type: '',
      external_ids: [],
      attributes: ['title'],
    });
    expect(destination).toMatchObject({
      scope: 'destination',
      target: 'object',
      container_type: 'group',
      external_ids: ['group-1'],
      attributes: [],
    });
    expect(grantSelector(destination)).toEqual({
      principal_id: principal,
      resource_type: 'user',
      operation: 'move',
      target: 'object',
      scope: 'destination',
      container_type: 'group',
    });
    expect(grantSelector(destination)).not.toHaveProperty('external_ids');
    expect(grantKey(target)).not.toBe(grantKey(destination));
  });

  it('refuses object ids for collections and attributes outside the chosen key', () => {
    const create = targetGrantChoices(types).find(
      (entry) => entry.resource_type === 'user' && entry.operation === 'create',
    );
    const update = targetGrantChoices(types).find(
      (entry) => entry.resource_type === 'user' && entry.operation === 'update',
    );
    if (!create || !update) throw new Error('fixtures missing');

    expect(() => targetGrant(principal, create, 'collection', ['user-1'], [])).toThrow(
      'invalid_request',
    );
    expect(() => targetGrant(principal, update, 'object', ['user-1'], ['enabled'])).toThrow(
      'invalid_request',
    );
    expect(() => targetGrant(principal, update, 'object', [], [])).toThrow('invalid_request');

    const reference = targetGrantChoices(types).find(
      (entry) => entry.resource_type === 'user' && entry.operation === 'access.grant',
    );
    if (!reference) throw new Error('reference fixture missing');
    expect(() => targetGrant(principal, reference, 'object', ['user-1'], ['title'])).toThrow(
      'invalid_request',
    );
  });
});
