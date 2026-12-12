import { expect, test } from '@playwright/test';
import { assertCredentialDelivery } from './mail-delivery-fixtures';

const previous = 'Login: e2e-login\nContact email: e2e-login@urm.qa';
const current = 'Login: c-e2e-login\nContact email: c-e2e-login@urm.qa';

test('credential delivery is isolated by confirmed identity in a shared mailbox', () => {
  assertCredentialDelivery([previous, current], 'c-e2e-login', 'c-e2e-login@urm.qa');
});

test('duplicate current delivery fails even alongside another legitimate run', () => {
  expect(() =>
    assertCredentialDelivery([previous, current, current], 'c-e2e-login', 'c-e2e-login@urm.qa'),
  ).toThrow();
  expect(() =>
    assertCredentialDelivery(
      [previous, current, 'Login: c-e2e-login\nContact email: wrong@urm.qa'],
      'c-e2e-login',
      'c-e2e-login@urm.qa',
    ),
  ).toThrow();
});

test('missing or incorrect current message body fails', () => {
  expect(() => assertCredentialDelivery([previous], 'c-e2e-login', 'c-e2e-login@urm.qa')).toThrow();
  expect(() =>
    assertCredentialDelivery(
      ['Login: c-e2e-login\nContact email: wrong@urm.qa'],
      'c-e2e-login',
      'c-e2e-login@urm.qa',
    ),
  ).toThrow();
});
