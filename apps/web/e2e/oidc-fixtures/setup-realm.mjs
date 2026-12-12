#!/usr/bin/env node
import { AMBIGUOUS_ROLE_MAPPINGS } from './ambiguous-roles.mjs';
// Заводит e2e-фикстуру Keycloak (realm/client/группы/пользователи) для
// джобы `e2e`. Без LDAP: плоский claim `groups` уже проверен на реальной
// LDAP-федерации; эта фикстура проверяет только собственный
// authorization_code flow urm-api против произвольного валидного ответа
// Keycloak. Идемпотентен: существующий realm не трогает.

function requireEnv(name) {
  const value = process.env[name];
  if (!value) throw new Error(`${name} не задан`);
  return value;
}

const KEYCLOAK_URL = requireEnv('HARNESS_KEYCLOAK_URL');
const E2E_BASE_URL = requireEnv('E2E_BASE_URL');
const REALM = 'urm';

const ADMIN_PASSWORD = requireEnv('HARNESS_KEYCLOAK_ADMIN_PASSWORD');
const CLIENT_SECRET = requireEnv('HARNESS_KEYCLOAK_E2E_CLIENT_SECRET');
const ADMIN_USER_PASSWORD = requireEnv('HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD');
const VIEWER_USER_PASSWORD = requireEnv('HARNESS_KEYCLOAK_E2E_VIEWER_PASSWORD');
// guests/e2e-guest: dedicated third fixture so
// settings-group-role-mapping.spec.ts's own group_role_mapping churn never
// collides with oidc-login.spec.ts's admin/viewer assertions.
const GUEST_USER_PASSWORD = requireEnv('HARNESS_KEYCLOAK_E2E_GUEST_PASSWORD');

async function runSequentially(items, fn) {
  for (const item of items) {
    if (await fn(item)) return true;
  }
  return false;
}

async function waitReady() {
  const ready = await runSequentially(Array.from({ length: 90 }), async () => {
    try {
      const response = await fetch(`${KEYCLOAK_URL}/realms/master`);
      if (response.ok) return true;
    } catch {
      // ещё не поднялся
    }
    await new Promise((resolve) => setTimeout(resolve, 2000));
    return false;
  });
  if (ready) return;
  throw new Error('keycloak не ответил /realms/master за 180 с');
}

async function adminToken() {
  const response = await fetch(`${KEYCLOAK_URL}/realms/master/protocol/openid-connect/token`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
    body: new URLSearchParams({
      grant_type: 'password',
      client_id: 'admin-cli',
      username: 'admin',
      password: ADMIN_PASSWORD,
    }),
  });
  if (!response.ok) {
    throw new Error(`admin-token: ${response.status} ${await response.text()}`);
  }
  const body = await response.json();
  return body.access_token;
}

// Форма клиента/маппера намеренно повторяет
// deploy/compose/harness/keycloak/realm-urm.json (тот же плоский claim
// `groups`, `full.path: false`), чтобы urm-api разбирал claim идентично
// боевой LDAP-федерированной фикстуре. LDAP-блок (`components`) сюда не
// входит: пользователи заведены в Keycloak напрямую.
function realmRepresentation() {
  return {
    realm: REALM,
    enabled: true,
    sslRequired: 'none',
    registrationAllowed: false,
    loginWithEmailAllowed: false,
    groups: [
      { name: 'urm-admin' },
      { name: 'viewers' },
      { name: 'guests' },
      { name: 'inbox-readers' },
      ...AMBIGUOUS_ROLE_MAPPINGS.map(({ group }) => ({ name: group })),
    ],
    clients: [
      {
        clientId: 'urm',
        enabled: true,
        protocol: 'openid-connect',
        publicClient: false,
        clientAuthenticatorType: 'client-secret',
        secret: CLIENT_SECRET,
        standardFlowEnabled: true,
        directAccessGrantsEnabled: false,
        redirectUris: [`${E2E_BASE_URL.replace(/\/$/, '')}/*`],
        webOrigins: ['+'],
        attributes: { 'post.logout.redirect.uris': '+' },
        protocolMappers: [
          {
            name: 'groups',
            protocol: 'openid-connect',
            protocolMapper: 'oidc-group-membership-mapper',
            consentRequired: false,
            config: {
              'claim.name': 'groups',
              'full.path': 'false',
              'id.token.claim': 'true',
              'access.token.claim': 'true',
              'userinfo.token.claim': 'true',
            },
          },
        ],
      },
    ],
    // email/firstName/lastName заполнены не для профиля, а потому что realm
    // по умолчанию требует их (Keycloak 26 User Profile) — без них вход
    // прерывается экраном "Update Account Information" вместо редиректа на
    // /api/auth/callback.
    users: [
      {
        username: 'e2e-admin',
        enabled: true,
        email: 'e2e-admin@example.com',
        emailVerified: true,
        firstName: 'E2e',
        lastName: 'Admin',
        groups: ['/urm-admin'],
        credentials: [{ type: 'password', value: ADMIN_USER_PASSWORD, temporary: false }],
      },
      {
        username: 'e2e-viewer',
        enabled: true,
        email: 'e2e-viewer@example.com',
        emailVerified: true,
        firstName: 'E2e',
        lastName: 'Viewer',
        groups: ['/viewers'],
        credentials: [{ type: 'password', value: VIEWER_USER_PASSWORD, temporary: false }],
      },
      {
        username: 'e2e-guest',
        enabled: true,
        email: 'e2e-guest@example.com',
        emailVerified: true,
        firstName: 'E2e',
        lastName: 'Guest',
        groups: ['/guests'],
        credentials: [{ type: 'password', value: GUEST_USER_PASSWORD, temporary: false }],
      },
      {
        username: 'e2e-ambiguous',
        enabled: true,
        email: 'e2e-ambiguous@example.com',
        emailVerified: true,
        firstName: 'E2e',
        lastName: 'Ambiguous',
        groups: AMBIGUOUS_ROLE_MAPPINGS.map(({ group }) => `/${group}`),
        // Reuse an existing isolated test credential, never a real identity.
        credentials: [{ type: 'password', value: GUEST_USER_PASSWORD, temporary: false }],
      },
      {
        // A mapped reader is separate from the deliberately unmapped viewer login fixture.
        username: 'e2e-inbox-reader',
        enabled: true,
        email: 'e2e-inbox-reader@example.com',
        emailVerified: true,
        firstName: 'E2e',
        lastName: 'Inbox',
        groups: ['/inbox-readers'],
        credentials: [{ type: 'password', value: VIEWER_USER_PASSWORD, temporary: false }],
      },
    ],
  };
}

async function main() {
  await waitReady();
  const token = await adminToken();
  const headers = { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' };

  const existing = await fetch(`${KEYCLOAK_URL}/admin/realms/${REALM}`, { headers });
  if (existing.ok) {
    console.log(`realm ${REALM} уже существует, пропускаю`);
    return;
  }
  if (existing.status !== 404) {
    throw new Error(`GET /admin/realms/${REALM}: ${existing.status} ${await existing.text()}`);
  }

  const created = await fetch(`${KEYCLOAK_URL}/admin/realms`, {
    method: 'POST',
    headers,
    body: JSON.stringify(realmRepresentation()),
  });
  if (!created.ok) {
    throw new Error(`POST /admin/realms: ${created.status} ${await created.text()}`);
  }
  console.log(`realm ${REALM} создан`);
}

try {
  await main();
} catch (error) {
  console.error(error);
  process.exitCode = 1;
}
