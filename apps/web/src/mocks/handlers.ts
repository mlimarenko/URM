// URM-STUB(api): мок ведёт себя как бэкенд URM — те же пути, методы, конверты,
// текстовые ошибки, пагинация, задержки и состояние между запросами.
// URM-STUB(dev): роль и сценарий приходят заголовками x-urm-dev-*.
import { matchesTableFilter, parseTableFilters } from '@/lib/table-filters';
import { http, HttpResponse, delay } from 'msw';
import { faker } from '@faker-js/faker';
import type {
  AccessGrant,
  AccessGrantReportItem,
  AuditEvent,
  DeadAccount,
  PersonDetail,
  PersonRequest,
  PersonSummary,
  ProcessBody,
  RunSummary,
  RunStepLogPage,
  RunVariables,
  Schedule,
} from '@/api/types';
import {
  forms,
  formByName,
  freezeTemplate,
  type DbTemplate,
  ADMIN_PRINCIPAL,
  type DbRun,
  type MockRunStep,
  type MockRunStepAttempt,
  accounts,
  accountsOf,
  actionCatalog,
  addAudit,
  advanceLiveRuns,
  allRoles,
  auditEvents,
  customRoles,
  grants,
  grantsOf,
  groupRoleMappings,
  groups,
  noticeLeadDays,
  people,
  personById,
  personRequestSeed,
  providers,
  qaRoles,
  replaceGroupRoleMappings,
  runs,
  runById,
  schedules,
  secrets,
  sourceById,
  sourceByName,
  sources,
  stepLogById,
  templateByName,
  templates,
} from './db';
import { validateBody } from './validate';
import { groupRoleMappingsSchema } from '@/api/endpoints';
import { brandingFixture } from '@/test/branding';
import { mockAccessInventory } from './access-inventory';
import {
  mockResourceDescriptor,
  mockResourceObservation,
  sourceResourceHandlers,
} from './source-resources';
import { resourceOperationHandlers } from './resource-operations';
import { resourceGrantHandlers } from './resource-grants';
import { principalDirectoryHandlers } from './principal-directory';
import defaultLogo from '../../../api/crates/urm-api/src/settings/branding.svg?raw';
import { isProcessBody } from '@/lib/process-graph';

const API = '/api';

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

async function readPayload(request: Request): Promise<Record<string, unknown> | Response> {
  try {
    const body: unknown = await request.json();
    return record(body) ? body : text(400, 'нужен объект JSON');
  } catch {
    return text(400, 'некорректный JSON');
  }
}

function checkRevision(
  payload: Record<string, unknown>,
  current: { revision: number; published: boolean },
  launch = false,
) {
  if (
    typeof payload.expected_revision !== 'number' ||
    !Number.isSafeInteger(payload.expected_revision) ||
    payload.expected_revision < 1
  )
    return text(400, 'нужна положительная expected_revision');
  if (payload.expected_revision !== current.revision)
    return text(409, 'процесс или форма изменились после чтения');
  if (launch && !current.published) return text(409, 'процесс не опубликован');
  if (launch && payload.variables !== undefined && !record(payload.variables))
    return text(400, 'variables должен быть объектом');
  return null;
}

async function checkMockResourceContext(
  request: Request,
  payload: Record<string, unknown>,
  template: DbTemplate,
): Promise<Response | null> {
  const declaration = template.resource_context;
  const context = payload.resource_context;
  if (!declaration)
    return context === undefined ? null : text(400, 'resource context is not declared');
  const blocked = await guard(request, 'sources.manage');
  if (blocked) return blocked;
  if (!record(context) || typeof context.observation_id !== 'string' || !record(context.ref))
    return text(400, 'resource context required');
  const observation = mockResourceObservation(context.observation_id);
  if (!observation || !sameContent(observation.ref, context.ref))
    return text(409, 'resource observation mismatch');
  const source = sourceById(observation.ref.source_id);
  if (
    !source ||
    !declaration.accepts.some(
      (entry) =>
        entry.provider_kind === source.kind &&
        entry.resource_type === observation.ref.resource_type,
    )
  )
    return text(409, 'resource context incompatible');
  if (!record(payload.variables)) return text(400, 'variables required');
  for (const [key, name] of Object.entries(declaration.bindings)) {
    const expected = observation.ref[key as keyof typeof observation.ref];
    if (payload.variables[name] !== undefined && payload.variables[name] !== expected)
      return text(409, 'resource binding conflict');
  }
  return null;
}

function sameContent(left: unknown, right: unknown): boolean {
  if (Array.isArray(left) && Array.isArray(right))
    return left.length === right.length && left.every((entry, i) => sameContent(entry, right[i]));
  if (record(left) && record(right))
    return (
      Object.keys(left).length === Object.keys(right).length &&
      Object.keys(left).every(
        (key) => Object.hasOwn(right, key) && sameContent(left[key], right[key]),
      )
    );
  return left === right;
}

function checkedGraph(value: unknown): ProcessBody | Response {
  const violations = validateBody(value);
  if (violations.length)
    return HttpResponse.json({ violations, message: 'граф не прошёл проверку' }, { status: 422 });
  return isProcessBody(value) ? value : text(422, 'некорректный граф');
}

function validFormSchema(value: unknown): value is Record<string, unknown> {
  return (
    record(value) &&
    value.type === 'object' &&
    record(value.properties) &&
    Array.isArray(value.required) &&
    value.required.every(
      (key) =>
        typeof key === 'string' && record(value.properties) && Object.hasOwn(value.properties, key),
    ) &&
    value.additionalProperties === false
  );
}

const formHandlers = [
  http.get(`${API}/forms`, async ({ request }) => {
    const query = await listedQuery(request, 'templates.publish');
    if (query instanceof Response) return query;
    const page = paginate(
      forms.map(({ id, name, title, revision, published, updated_at }) => ({
        id,
        name,
        title,
        revision,
        published,
        updated_at,
      })),
      query,
    );
    return HttpResponse.json({ items: page.items, total: page.total });
  }),
  http.post(`${API}/forms`, async ({ request }) => {
    const payload = await namedEntityPayload(request, 'templates.publish', 'нужно имя формы');
    if (payload instanceof Response) return payload;
    if (formByName(payload.name)) return text(409, 'форма уже есть');
    if (!validFormSchema(payload.schema)) return text(422, 'некорректная схема формы');
    const form = {
      id: faker.string.uuid(),
      name: payload.name,
      title: typeof payload.schema.title === 'string' ? payload.schema.title : '',
      schema: payload.schema,
      revision: 1,
      published: false,
      created_at: new Date().toISOString(),
      updated_at: new Date().toISOString(),
    };
    forms.push(form);
    return HttpResponse.json(form, { status: 201 });
  }),
  http.get(`${API}/forms/:name`, async ({ request, params }) => {
    const form = await formFor(request, String(params.name));
    return form instanceof Response ? form : HttpResponse.json(form);
  }),
  http.put(`${API}/forms/:name`, async ({ request, params }) => {
    const input = await revisionPayload(formFor(request, String(params.name)), request);
    if (input instanceof Response) return input;
    const { entity: form, payload } = input;
    if (!validFormSchema(payload.schema)) return text(422, 'некорректная схема формы');
    if (!sameContent(form.schema, payload.schema)) {
      form.schema = payload.schema;
      form.revision++;
      form.published = false;
      form.updated_at = new Date().toISOString();
      form.title = typeof payload.schema.title === 'string' ? payload.schema.title : '';
    }
    return HttpResponse.json(form);
  }),
  http.post(`${API}/forms/:name/publish`, async ({ request, params }) => {
    const input = await revisionPayload(formFor(request, String(params.name)), request);
    if (input instanceof Response) return input;
    const { entity: form } = input;
    if (!form.published) {
      form.published = true;
      form.revision++;
      form.updated_at = new Date().toISOString();
    }
    return HttpResponse.json(form);
  }),
  http.delete(`${API}/forms/:name`, async ({ request, params }) => {
    const form = await formFor(request, String(params.name));
    if (form instanceof Response) return form;
    forms.splice(forms.indexOf(form), 1);
    return new HttpResponse(null, { status: 204 });
  }),
];

type Scenario = '' | 'empty' | 'error' | 'slow' | 'denied';

function scenario(request: Request): Scenario {
  const value = request.headers.get('x-urm-dev-scenario');
  return value === 'empty' || value === 'error' || value === 'slow' || value === 'denied'
    ? value
    : '';
}

function roleName(request: Request): string | null {
  if (scenario(request) === 'denied') return null;
  const name = request.headers.get('x-urm-dev-role') ?? 'urm-admin';
  return [...allRoles(), ...qaRoles].find((role) => role.name === name)?.name ?? null;
}

function permissionsFor(role: string | null): string[] {
  return [...allRoles(), ...qaRoles].find((r) => r.name === role)?.permissions ?? [];
}

/** Мок-сервер, как и живой API, называет трассу в каждом отказе. */
const MOCK_TRACEPARENT = `00-${'1'.repeat(32)}-${'2'.repeat(16)}-01`;
const text = (status: number, body: string) =>
  new HttpResponse(body, {
    status,
    headers: { 'content-type': 'text/plain; charset=utf-8', traceparent: MOCK_TRACEPARENT },
  });

/** Общая обёртка: сценарии «долго», «ошибка», «нет прав». */
async function guard(
  request: Request,
  required: string | string[] | null,
): Promise<Response | null> {
  const sc = scenario(request);
  if (sc === 'slow') await delay(2600);
  else await delay(faker.number.int({ min: 90, max: 320 }));

  if (sc === 'error') return text(500, 'внутренняя ошибка сервера: urm-api panic (мок-сценарий)');
  let rights: string[];
  if (Array.isArray(required)) rights = required;
  else if (required) rights = [required];
  else rights = [];
  if (
    rights.length &&
    !rights.some((permission) => permissionsFor(roleName(request)).includes(permission))
  ) {
    return text(403, `недостаточно прав: требуется ${rights.join(' или ')}`);
  }
  return null;
}

function paginate<T>(items: T[], url: URL) {
  const limit = Math.min(Number(url.searchParams.get('limit') ?? 25), 200);
  const offset = Number(url.searchParams.get('offset') ?? 0);
  return {
    items: items.slice(offset, offset + limit),
    total: items.length,
    limit,
    offset,
  };
}

const isEmpty = (request: Request) => scenario(request) === 'empty';

const EMPTY_PAGE = { items: [], total: 0, limit: 25, offset: 0 } as const;

// Общий вход списочной ручки: права, сценарий «пусто» и разобранный URL.
// Возвращает готовый ответ, если дальше идти не нужно, либо URL для выборки.
async function listedQuery(
  request: Request,
  permission: string | string[],
): Promise<URL | Response> {
  const blocked = await guard(request, permission);
  if (blocked) return blocked;
  if (isEmpty(request)) return HttpResponse.json(EMPTY_PAGE);
  return new URL(request.url);
}

async function auditListQuery(request: Request): Promise<URL | Response> {
  const blocked = await guard(request, 'audit.read');
  if (blocked) return blocked;
  if (isEmpty(request)) return HttpResponse.json({ items: [], total: 0 });
  return new URL(request.url);
}

function reportPage<T>(items: T[], url: URL) {
  const limit = Math.min(Math.max(Number(url.searchParams.get('limit') ?? 50), 1), 100);
  const offset = Math.max(Number(url.searchParams.get('offset') ?? 0), 0);
  return { items: items.slice(offset, offset + limit), total: items.length };
}

type GrantReportState = 'approaching' | 'overdue' | 'expired_revoked';

function reportState(grant: AccessGrant, now: number): GrantReportState | null {
  if (grant.revoked_at) return grant.revoke_reason === 'expired' ? 'expired_revoked' : null;
  // Бессрочный доступ не попадает ни в «истекающие», ни в «просроченные».
  if (!grant.expires_at) return null;
  const deadline = new Date(grant.expires_at).getTime();
  if (deadline <= now) return 'overdue';
  const lead = noticeLeadDays(grant);
  if (lead === null) return null;
  if (deadline - lead * 86_400_000 <= now) return 'approaching';
  return null;
}

function toGrantReportItem(grant: AccessGrant, state: GrantReportState): AccessGrantReportItem {
  const account = accounts.find((candidate) => candidate.id === grant.account_id);
  if (!account) throw new Error('Grant references a missing account');
  return {
    id: grant.id,
    person_id: grant.person_id,
    person_name: personById(grant.person_id)?.display_name ?? '',
    account_id: grant.account_id,
    account_external_id: account.external_id,
    account_locator_dn: account.locator_dn,
    login: account.login,
    group_id: grant.group_id,
    group_external_id: grant.group_external_id,
    group_locator_dn: grant.group_locator_dn,
    source_id: grant.source_id,
    source_name: grant.source_name,
    granted_at: grant.granted_at,
    expires_at: grant.expires_at,
    notice_policy: grant.notice_policy,
    state,
    apply_state: grant.apply_state,
    applied_at: grant.applied_at,
    apply_error: grant.apply_error,
    revoked_at: grant.revoked_at,
    revoke_reason: grant.revoke_reason,
    membership_removed_at: grant.membership_removed_at,
    remove_error: grant.remove_error,
  };
}

async function authorizedEntity<T>(
  request: Request,
  permission: string | string[],
  id: string,
  lookup: (id: string) => T | undefined,
  notFound: string,
): Promise<T | Response> {
  const blocked = await guard(request, permission);
  if (blocked) return blocked;
  return lookup(id) ?? text(404, notFound);
}

function authoredTemplate(request: Request, name: string) {
  return authorizedEntity(request, 'templates.publish', name, templateByName, 'процесс не найден');
}

/** Форма по имени: право templates.publish, иначе отказ или 404. */
function formFor(request: Request, name: string) {
  return authorizedEntity(request, 'templates.publish', name, formByName, 'форма не найдена');
}

/** Тело создания формы или процесса: право, объект JSON и допустимое имя. */
async function namedEntityPayload(
  request: Request,
  permission: string,
  missingName: string,
): Promise<(Record<string, unknown> & { name: string }) | Response> {
  const blocked = await guard(request, permission);
  if (blocked) return blocked;
  const payload = await readPayload(request);
  if (payload instanceof Response) return payload;
  if (typeof payload.name !== 'string' || !/^[a-z0-9][a-z0-9_-]*$/.test(payload.name))
    return text(400, missingName);
  return { ...payload, name: payload.name };
}

/** Тело изменяющей ручки: найденная запись, объект JSON и сверка ревизии. */
async function revisionPayload<T extends { revision: number; published: boolean }>(
  loaded: Promise<T | Response>,
  request: Request,
  launch = false,
): Promise<{ entity: T; payload: Record<string, unknown> } | Response> {
  const entity = await loaded;
  if (entity instanceof Response) return entity;
  const payload = await readPayload(request);
  if (payload instanceof Response) return payload;
  const conflict = checkRevision(payload, entity, launch);
  if (conflict) return conflict;
  return { entity, payload };
}

/** Вход ручек запуска: право runs.start, тело, ревизия и контекст ресурса. */
async function runPayload(request: Request, name: string) {
  const input = await revisionPayload(
    authorizedEntity(request, 'runs.start', name, templateByName, 'процесс не найден'),
    request,
    true,
  );
  if (input instanceof Response) return input;
  const { entity: template, payload } = input;
  const contextError = await checkMockResourceContext(request, payload, template);
  if (contextError) return contextError;
  return { template, payload };
}

/* ------------------------------ API-токены ------------------------------ */

interface DemoTicket {
  id: string;
  name: string;
  permissions: string[];
  created_at: string;
  expires_at: string | null;
  revoked_at: string | null;
  last_used_at: string | null;
}

const demoTokens: DemoTicket[] = [];

const tokenHandlers = [
  http.get(`${API}/tokens`, () => HttpResponse.json(demoTokens)),
  http.post(`${API}/tokens`, async ({ request }) => {
    const body = (await request.json()) as {
      name?: string;
      permissions?: string[];
      expires_at?: string | null;
    };
    const id = crypto.randomUUID();
    const summary: DemoTicket = {
      id,
      name: body.name ?? '',
      permissions: body.permissions ?? [],
      created_at: new Date().toISOString(),
      expires_at: body.expires_at ?? null,
      revoked_at: null,
      last_used_at: null,
    };
    demoTokens.unshift(summary);
    return HttpResponse.json(
      {
        ...summary,
        token: `urm_${crypto.randomUUID().replaceAll('-', '')}${crypto.randomUUID().replaceAll('-', '')}`,
      },
      { status: 201 },
    );
  }),
  http.delete(`${API}/tokens/:id`, ({ params }) => {
    const token = demoTokens.find((item) => item.id === params.id);
    if (!token) return text(404, 'token not found');
    token.revoked_at = new Date().toISOString();
    return new HttpResponse(null, { status: 204 });
  }),
];

/* ------------------------------ Вход и права ------------------------------ */

// The development fixture is OIDC-only; it does not simulate a local account.
let authCsrf = crypto.randomUUID();
const authHandlers = [
  http.get(`${API}/auth/methods`, () => HttpResponse.json({ oidc: true, local: false })),
  http.get(`${API}/auth/csrf`, () => HttpResponse.json({ csrf_token: authCsrf })),
  http.post(`${API}/auth/local/login`, () => text(503, 'local authentication unavailable')),
  http.get(`${API}/auth/me`, async ({ request }) => {
    await delay(scenario(request) === 'slow' ? 1800 : 120);
    const role = roleName(request);
    const permissions = permissionsFor(role);
    if (role === null) {
      // сервер возвращает пользователя без роли на /?auth=denied
      return HttpResponse.json({
        subject: 'guest@romashka.local',
        display_name: 'Гость',
        role: null,
        permissions: [],
      });
    }
    const named: Record<string, string> = {
      'urm-admin': 'Ковалёва Анна Сергеевна',
      'urm-operator': 'Гусев Пётр Иванович',
      'urm-readonly': 'Носова Ирина Петровна',
    };
    return HttpResponse.json({
      subject: `${role}@romashka.local`,
      display_name: named[role] ?? role,
      role,
      permissions,
    });
  }),
  http.get(`${API}/auth/login`, () => HttpResponse.redirect('/', 302)),
  http.post(`${API}/auth/logout`, async ({ request }) => {
    // Malformed JSON is an invalid challenge, never permission to perform the write.
    const body: unknown = await request.json().catch(() => null);
    if (
      typeof body !== 'object' ||
      body === null ||
      !('csrf_token' in body) ||
      body.csrf_token !== authCsrf
    ) {
      return text(403, 'invalid csrf challenge');
    }
    await delay(120);
    authCsrf = crypto.randomUUID();
    return new HttpResponse(null, { status: 204 });
  }),
];

/* ---------------------------------- Люди ---------------------------------- */

// Заявки на создание: одна очередь на обе формы карточки — новую
// (`person_request`, ждёт решения) и прежнюю (`person_create_request`, уже у
// источника). `createdMs` — только для прежней: без воркера она «созревает».
interface StoredRequest {
  card: PersonRequest;
  createdMs: number;
}

const requestStore: StoredRequest[] = personRequestSeed.map((card) => ({
  card,
  createdMs: Date.now(),
}));

const requestActor = (): PersonRequest['requested_by'] => ({
  subject: ADMIN_PRINCIPAL.subject,
  display_name: ADMIN_PRINCIPAL.display_name,
});

function storedRequest(id: string): StoredRequest | undefined {
  return requestStore.find((entry) => entry.card.id === id);
}

// Прежняя заявка без воркера: остаётся `pending`, пока источник не ответил, и
// через несколько секунд мок считает, что он ответил. Согласование так не живёт.
function completeSourceRequest(entry: StoredRequest): void {
  if (entry.card.state !== 'pending') return;
  if (Date.now() - entry.createdMs < 6000) return;
  entry.card.state = 'created';
  const person = entry.card.person_id ? personById(entry.card.person_id) : null;
  if (person) addAudit('person.create', person.id);
}

// Решение по заявке: одна проверка на `approve` и `reject`, чтобы обе ручки
// одинаково отвечали 404/409 и не расходились в поведении. Возвращает либо
// готовый отказ, либо открытую к решению запись с телом запроса.
async function openDecision(
  request: Request,
  id: string,
): Promise<{ entry: StoredRequest; body: { reason?: string } } | { response: Response }> {
  const blocked = await guard(request, 'people.approve');
  if (blocked) return { response: blocked };
  const entry = storedRequest(id);
  if (!entry) return { response: text(404, 'заявка не найдена') };
  if (entry.card.state !== 'pending_approval') {
    return { response: text(409, 'заявка уже решена, повторное решение невозможно') };
  }
  const body = (await request.json().catch(() => ({}))) as { reason?: string };
  return { entry, body };
}

// Карточка заявки на создание: оба пути создания ведут одну запись
// `requestStore`, различаются только состоянием и вердиктом по человеку.
function newRequestCard(
  input: { sourceName: string; login: string; givenName: string; surname: string; mail: string },
  verdict: { id: string; state: string; personId: string | null; sourceRequestId: string | null },
): StoredRequest {
  return {
    createdMs: Date.now(),
    card: {
      id: verdict.id,
      source_name: input.sourceName,
      login: input.login,
      given_name: input.givenName,
      surname: input.surname,
      mail: input.mail,
      state: verdict.state,
      person_id: verdict.personId,
      error: null,
      requested_by: requestActor(),
      requested_at: new Date().toISOString(),
      decided_at: null,
      decided_by: null,
      reason: null,
      source_request_id: verdict.sourceRequestId,
    },
  };
}

function toSummary(p: (typeof people)[number]): PersonSummary {
  return {
    id: p.id,
    display_name: p.display_name,
    primary_source_id: p.primary_source_id,
    primary_source_name: sourceById(p.primary_source_id)?.name ?? 'Неизвестный источник',
    created_at: p.created_at,
    retired_at: p.retired_at,
  };
}

const peopleHandlers = [
  http.get(`${API}/people`, async ({ request }) => {
    const listed = await listedQuery(request, 'people.read');
    if (listed instanceof Response) return listed;
    const url = listed;
    const q = (url.searchParams.get('q') ?? '').trim().toLowerCase();
    const sourceId = url.searchParams.get('source_id');
    let list = people;
    if (q) {
      list = list.filter(
        (p) =>
          p.display_name.toLowerCase().includes(q) ||
          p.login.includes(q) ||
          p.mail.includes(q) ||
          p.department.toLowerCase().includes(q),
      );
    }
    if (sourceId) list = list.filter((p) => p.primary_source_id === sourceId);
    return HttpResponse.json(paginate(list.map(toSummary), url));
  }),

  // Очередь согласования: автор видит свои заявки, держатель people.approve — все.
  http.get(`${API}/people/requests`, async ({ request }) => {
    const listed = await listedQuery(request, ['people.create', 'people.approve']);
    if (listed instanceof Response) return listed;
    const url = listed;
    const state = url.searchParams.get('state');
    const approver = permissionsFor(roleName(request)).includes('people.approve');
    let list = requestStore.map((entry) => entry.card);
    if (!approver) {
      list = list.filter((card) => card.requested_by?.subject === ADMIN_PRINCIPAL.subject);
    }
    if (state) list = list.filter((card) => card.state === state);
    return HttpResponse.json(paginate(list, url));
  }),

  http.get(`${API}/people/requests/:id`, async ({ request, params }) => {
    const blocked = await guard(request, ['people.create', 'people.approve']);
    if (blocked) return blocked;
    const entry = storedRequest(String(params.id));
    if (!entry) return text(404, 'заявка не найдена');
    completeSourceRequest(entry);
    return HttpResponse.json(entry.card);
  }),

  http.post(`${API}/people/requests/:id/approve`, async ({ request, params }) => {
    const open = await openDecision(request, String(params.id));
    if ('response' in open) return open.response;
    const { entry, body } = open;
    entry.card.state = 'approved';
    entry.card.decided_at = new Date().toISOString();
    entry.card.decided_by = requestActor();
    entry.card.reason = body.reason?.trim() ? body.reason.trim() : null;
    addAudit('person.create.approved', `request:${entry.card.id}`);
    return HttpResponse.json(entry.card);
  }),

  http.post(`${API}/people/requests/:id/reject`, async ({ request, params }) => {
    const open = await openDecision(request, String(params.id));
    if ('response' in open) return open.response;
    const { entry, body } = open;
    const reason = body.reason?.trim();
    if (!reason) return text(400, 'reason must not be empty');
    entry.card.state = 'rejected';
    entry.card.decided_at = new Date().toISOString();
    entry.card.decided_by = requestActor();
    entry.card.reason = reason;
    addAudit('person.create.rejected', `request:${entry.card.id}`);
    return HttpResponse.json(entry.card);
  }),

  http.get(`${API}/people/:id`, async ({ request, params }) => {
    const blocked = await guard(request, 'people.read');
    if (blocked) return blocked;
    const person = personById(String(params.id));
    if (!person) return text(404, 'человек не найден');
    const detail: PersonDetail = {
      id: person.id,
      display_name: person.display_name,
      primary_source_id: person.primary_source_id,
      primary_source_name: sourceById(person.primary_source_id)?.name ?? 'Неизвестный источник',
      created_at: person.created_at,
      accounts: accountsOf(person.id),
      retirement: person.retired_at
        ? {
            retired_at: person.retired_at,
            retired_by_principal_id: person.retired_by,
            reason: person.retired_reason,
            offboarding: person.offboarding,
          }
        : null,
    };
    return HttpResponse.json(detail);
  }),

  http.post(`${API}/people`, async ({ request }) => {
    const blocked = await guard(request, 'people.create');
    if (blocked) return blocked;
    const body = (await request.json()) as {
      source_name: string;
      login: string;
      given_name: string;
      surname: string;
      mail: string;
    };
    const source = sourceByName(body.source_name);
    if (!source) return text(400, `источник «${body.source_name}» не найден`);
    if (!source.can_create_person) {
      return text(409, `источник «${source.name}» не умеет создавать людей`);
    }
    if (people.some((p) => p.login === body.login)) {
      return text(409, `логин «${body.login}» уже занят`);
    }
    const requestId = faker.string.uuid();
    // Согласование включено: заявка ждёт решения, источника не касаемся.
    if (source.requires_person_approval) {
      if (
        requestStore.some(
          (entry) =>
            entry.card.state === 'pending_approval' &&
            entry.card.source_name === source.name &&
            entry.card.login.toLowerCase() === body.login.toLowerCase(),
        )
      ) {
        return text(409, `заявка на логин «${body.login}» уже ждёт согласования`);
      }
      requestStore.unshift(
        newRequestCard(
          {
            sourceName: source.name,
            login: body.login,
            givenName: body.given_name,
            surname: body.surname,
            mail: body.mail,
          },
          { id: requestId, state: 'pending_approval', personId: null, sourceRequestId: null },
        ),
      );
      addAudit('person.create.requested', `request:${requestId}`);
      return HttpResponse.json(
        {
          id: requestId,
          source_name: body.source_name,
          login: body.login,
          state: 'pending_approval',
          person_id: null,
          error: null,
          created_at: new Date().toISOString(),
        },
        { status: 202 },
      );
    }
    const id = faker.string.uuid();
    people.unshift({
      id,
      display_name: `${body.surname} ${body.given_name}`,
      given_name: body.given_name,
      surname: body.surname,
      login: body.login,
      department: 'ИТ',
      title: 'специалист',
      primary_source_id: source.id,
      created_at: new Date().toISOString(),
      retired_at: null,
      retired_reason: null,
      retired_by: null,
      offboarding: null,
      mail: body.mail,
    });
    requestStore.unshift(
      newRequestCard(
        {
          sourceName: source.name,
          login: body.login,
          givenName: body.given_name,
          surname: body.surname,
          mail: body.mail,
        },
        { id: requestId, state: 'pending', personId: id, sourceRequestId: requestId },
      ),
    );
    addAudit('person.create.requested', `person:${id}`);
    return HttpResponse.json(
      {
        id: requestId,
        source_name: body.source_name,
        login: body.login,
        state: 'pending',
        person_id: null,
        error: null,
        created_at: new Date().toISOString(),
      },
      { status: 202 },
    );
  }),

  http.post(`${API}/people/:id/retire`, async ({ request, params }) => {
    const person = await authorizedEntity(
      request,
      'people.manage',
      String(params.id),
      personById,
      'человек не найден',
    );
    if (person instanceof Response) return person;
    if (
      grantsOf(person.id).some(
        (grant) =>
          !grant.revoked_at ||
          grant.write_in_flight ||
          (['urm', 'adopted'].includes(grant.ownership) && !grant.membership_removed_at),
      )
    ) {
      return text(409, 'access must be closed by a process before person archival');
    }
    if (person.retired_at && person.offboarding?.state !== 'failed') {
      return text(409, 'увольнение уже выполнено, повтор возможен только если офбординг упал');
    }
    const body = (await request.json().catch(() => ({}))) as { reason?: string };
    const run = runs.find((r) => r.workflow_type === 'urm.person-offboarding') ?? null;
    person.retired_at = person.retired_at ?? new Date().toISOString();
    person.retired_reason = body.reason ?? null;
    person.retired_by = ADMIN_PRINCIPAL.subject;
    person.offboarding = {
      id: faker.string.uuid(),
      state: 'running',
      run_id: run?.id ?? null,
      created_at: new Date().toISOString(),
    };
    addAudit('person.retire', person.id);
    return new HttpResponse(null, { status: 204 });
  }),
];

/* -------------------------------- Доступы --------------------------------- */

const grantHandlers = [
  http.post(`${API}/access/eligibility`, async ({ request }) => {
    const blocked = await guard(request, 'access.read');
    if (blocked) return blocked;
    const body = await readPayload(request);
    if (body instanceof Response) return body;
    const { action, person_id, account_id, group_id, grant_id, scope } = body;
    const uuid = (value: unknown) =>
      typeof value === 'string' &&
      /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value) &&
      value !== '00000000-0000-0000-0000-000000000000';
    const membership = action === 'access.grant' || action === 'access.adopt';
    const renew = action === 'access.renew';
    const revoke = action === 'access.revoke';
    const keys = membership
      ? ['action', 'person_id', 'account_id', 'group_id']
      : renew
        ? ['action', 'person_id', 'grant_id']
        : ['action', 'person_id', 'scope', 'grant_id'];
    if (
      (!membership && !renew && !revoke) ||
      Object.keys(body).some((key) => !keys.includes(key)) ||
      !uuid(person_id) ||
      (membership && (!uuid(account_id) || !uuid(group_id))) ||
      (renew && !uuid(grant_id)) ||
      (revoke &&
        !((scope === 'grant' && uuid(grant_id)) || (scope === 'person' && grant_id == null)))
    )
      return text(400, 'некорректная цель доступа');
    const deny = (reason: string) => HttpResponse.json({ eligible: false, reason });
    const person = personById(person_id as string);
    if (!person || (person.retired_at && !revoke)) return deny('target_unavailable');
    if (membership) {
      const account = accounts.find(
        (item) => item.id === account_id && item.person_id === person.id,
      );
      if (!account) return deny('target_unavailable');
      const group = groups.find(
        (item) => item.id === group_id && item.source_id === account.source_id,
      );
      const permissions = permissionsFor(roleName(request));
      if (
        !group?.management_available ||
        !permissions.includes('access.manage') ||
        !permissions.includes('runs.start') ||
        roleName(request) !== 'urm-admin'
      )
        return deny('managed_access_unavailable');
      return HttpResponse.json({ eligible: true, reason: null });
    }
    const targets = grantsOf(person.id).filter((grant) =>
      grant_id ? grant.id === grant_id : !grant.revoked_at,
    );
    if (!targets.length) return deny('no_targets');
    // The public mock grant model has no provider receipt; never invent authority.
    return deny('accepted_receipt_missing');
  }),
  http.get(`${API}/access`, async ({ request }) => {
    const query = await listedQuery(request, 'access.read');
    if (query instanceof Response) return query;
    return HttpResponse.json({
      ...paginate(mockAccessInventory(query), query),
      sources: sources
        .filter((source) => source.kind === 'directory.ldap')
        .map(({ id, name }) => ({ id, name })),
    });
  }),
  http.get(`${API}/people/:id/grants`, async ({ request, params }) => {
    const blocked = await guard(request, 'access.read');
    if (blocked) return blocked;
    if (isEmpty(request)) return HttpResponse.json(paginate([], new URL(request.url)));
    return HttpResponse.json(paginate(grantsOf(String(params.id)), new URL(request.url)));
  }),
  http.get(`${API}/people/:id/grants/:gid/notices`, async ({ request, params }) => {
    const grant = await authorizedEntity(
      request,
      'access.read',
      String(params.gid),
      (id) =>
        grants.find(
          (candidate) => candidate.id === id && candidate.person_id === String(params.id),
        ),
      'доступ не найден',
    );
    if (grant instanceof Response) return grant;
    // The browser mock does not execute SMTP or fabricate a delivery receipt.
    return HttpResponse.json({ items: [] });
  }),
];

/* --------------------------- Источники и секреты -------------------------- */

const sourceHandlers = [
  http.get(`${API}/sources/groups/choices`, async ({ request }) => {
    const blocked = await guard(request, 'access.manage');
    if (blocked) return blocked;
    if (isEmpty(request)) return HttpResponse.json([]);
    return HttpResponse.json(
      sources
        .filter((source) => groups.some((group) => group.source_id === source.id))
        .map(({ id, name }) => ({ id, name }))
        .sort((a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id)),
    );
  }),
  http.get(`${API}/sources`, async ({ request }) => {
    const blocked = await guard(request, 'sources.manage');
    if (blocked) return blocked;
    if (isEmpty(request)) return HttpResponse.json([]);
    return HttpResponse.json(sources);
  }),
  http.post(`${API}/sources`, async ({ request }) => {
    const blocked = await guard(request, 'sources.manage');
    if (blocked) return blocked;
    const body = (await request.json()) as {
      name: string;
      kind: string;
      config: Record<string, unknown>;
      requires_person_approval?: boolean;
    };
    if (sourceByName(body.name)) return text(409, `источник «${body.name}» уже существует`);
    if (!providers.some((p) => p.kind === body.kind))
      return text(400, `неизвестный тип «${body.kind}»`);
    const source = {
      id: faker.string.uuid(),
      name: body.name,
      kind: body.kind,
      config: body.config,
      can_create_person: body.kind === 'directory.ldap' && Boolean(body.config.allow_writes),
      requires_person_approval: Boolean(body.requires_person_approval),
      sync_requested_at: null,
      created_at: new Date().toISOString(),
      updated_at: new Date().toISOString(),
      allows_writes: Boolean(body.config.allow_writes),
      reachable: true,
      unreachable_error: null,
    };
    sources.push(source);
    addAudit('source.create', `source:${source.name}`);
    return HttpResponse.json(source, { status: 201 });
  }),
  http.put(`${API}/sources/:name`, async ({ request, params }) => {
    const source = await authorizedEntity(
      request,
      'sources.manage',
      String(params.name),
      sourceByName,
      'источник не найден',
    );
    if (source instanceof Response) return source;
    const body = (await request.json()) as {
      name: string;
      kind: string;
      config: Record<string, unknown>;
      requires_person_approval?: boolean;
    };
    if (body.name !== source.name) return text(400, 'body name must match the path name');
    if (!providers.some((provider) => provider.kind === body.kind))
      return text(400, 'неизвестный тип источника');
    source.kind = body.kind;
    source.config = body.config;
    source.allows_writes = Boolean(body.config.allow_writes);
    source.can_create_person = body.kind === 'directory.ldap' && source.allows_writes;
    source.requires_person_approval = Boolean(body.requires_person_approval);
    source.updated_at = new Date().toISOString();
    addAudit('source.update', `source:${source.name}`);
    return HttpResponse.json(source);
  }),
  http.delete(`${API}/sources/:name`, async ({ request, params }) => {
    const blocked = await guard(request, 'sources.manage');
    if (blocked) return blocked;
    const index = sources.findIndex((s) => s.name === String(params.name));
    const source = sources[index];
    if (!source) return text(404, 'источник не найден');
    if (accounts.some((a) => a.source_id === source.id)) {
      return text(409, 'источник нельзя удалить: с ним связаны учётки');
    }
    addAudit('source.delete', `source:${source.name}`);
    sources.splice(index, 1);
    return new HttpResponse(null, { status: 204 });
  }),
  http.post(`${API}/sources/:name/sync`, async ({ request, params }) => {
    const source = await authorizedEntity(
      request,
      'sources.manage',
      String(params.name),
      sourceByName,
      'источник не найден',
    );
    if (source instanceof Response) return source;
    if (
      source.sync_requested_at &&
      Date.now() - new Date(source.sync_requested_at).getTime() < 15000
    ) {
      return text(409, 'синхронизация уже запрошена');
    }
    source.sync_requested_at = new Date().toISOString();
    addAudit('source.sync_requested', `source:${source.name}`);
    return HttpResponse.json({ sync_requested_at: source.sync_requested_at }, { status: 202 });
  }),
  // URM-STUB(api): каталог групп источника, доступен только выдающему доступ.
  http.get(`${API}/sources/:name/groups`, async ({ request, params }) => {
    const source = await authorizedEntity(
      request,
      'access.manage',
      String(params.name),
      sourceByName,
      'источник не найден',
    );
    if (source instanceof Response) return source;
    const url = new URL(request.url);
    const q = (url.searchParams.get('q') ?? '').trim().toLowerCase();
    let list = groups.filter((g) => g.source_id === source.id);
    if (url.searchParams.get('managed_only') === 'true')
      list = list.filter((group) => group.management_available);
    if (q)
      list = list.filter(
        (g) => g.display_name.toLowerCase().includes(q) || g.external_id.toLowerCase().includes(q),
      );
    return HttpResponse.json(paginate(list, url));
  }),
  http.get(`${API}/providers`, async ({ request }) => {
    const blocked = await guard(request, 'sources.manage');
    if (blocked) return blocked;
    return HttpResponse.json(
      providers.map((provider) => ({
        ...provider,
        resources: mockResourceDescriptor(provider.kind),
      })),
    );
  }),
  // URM-STUB(api): каталог действий плагинов, схемы принадлежат worker manifest.
  http.get(`${API}/actions`, async ({ request }) => {
    const blocked = await guard(request, 'templates.publish');
    if (blocked) return blocked;
    return HttpResponse.json(actionCatalog);
  }),
];

const secretHandlers = [
  http.get(`${API}/secrets`, async ({ request }) => {
    const blocked = await guard(request, 'secrets.manage');
    if (blocked) return blocked;
    if (isEmpty(request)) return HttpResponse.json([]);
    return HttpResponse.json(secrets);
  }),
  http.post(`${API}/secrets`, async ({ request }) => {
    const blocked = await guard(request, 'secrets.manage');
    if (blocked) return blocked;
    const body = (await request.json()) as { name: string; value: string };
    if (!body.name || !body.value) return text(400, 'нужны имя и значение');
    if (secrets.some((s) => s.name === body.name))
      return text(409, 'секрет с таким именем уже есть');
    const secret = { name: body.name, key_version: 1, created_at: new Date().toISOString() };
    secrets.push(secret);
    addAudit('secret.create', `secret:${secret.name}`);
    // значение не возвращается никогда
    return HttpResponse.json(secret, { status: 201 });
  }),
  http.delete(`${API}/secrets/:name`, async ({ request, params }) => {
    const blocked = await guard(request, 'secrets.manage');
    if (blocked) return blocked;
    const name = String(params.name);
    const index = secrets.findIndex((s) => s.name === name);
    if (index < 0) return text(404, 'секрет не найден');
    const usedBy = sources.find((s) => JSON.stringify(s.config).includes(name));
    if (usedBy) return text(409, `секрет используется источником «${usedBy.name}»`);
    secrets.splice(index, 1);
    addAudit('secret.delete', `secret:${name}`);
    return new HttpResponse(null, { status: 204 });
  }),
];

/* -------------------------------- Процессы -------------------------------- */

function newRun(templateName: string, dryRun: boolean) {
  const template = templateByName(templateName);
  if (!template) throw new Error('Запускаемый процесс отсутствует в фикстуре');
  const steps: MockRunStep[] = template.body.nodes.map((n) => {
    const startedAt = new Date().toISOString();
    const attempt: MockRunStepAttempt = {
      id: faker.string.uuid(),
      attempt: 1,
      max_attempts: 1,
      status: 'planned',
      started_at: startedAt,
      finished_at: null,
      detail: null,
      inputs: null,
      outputs: null,
    };
    return {
      id: faker.string.uuid(),
      name: n.id,
      node_id: n.id,
      phase: 'execution' as const,
      form_wait_id: null,
      status: 'planned' as const,
      attempt: 1,
      max_attempts: 1,
      started_at: startedAt,
      finished_at: null,
      detail: null,
      inputs: null,
      outputs: null,
      attempts: [attempt],
    };
  });
  const run = {
    id: faker.string.uuid(),
    workflow_type: 'urm.run-template',
    template_name: template.name,
    template_revision: template.revision,
    schedule_id: null,
    is_dry_run: dryRun,
    source_id: null,
    source_name: null,
    status: 'running' as const,
    started_at: new Date().toISOString(),
    finished_at: null,
    error: null,
    payload_cleaned_at: null,
    payload_cleanup_available: false,
    payload_cleanup_unavailable_reason: 'running' as const,
    cancel_requested_at: null,
    cancel_requested_by: null,
    temporal_workflow_id: `urm.run-template:${faker.string.alphanumeric(10)}`,
    temporal_run_id: faker.string.uuid(),
    template_run_request_id: faker.string.uuid(),
    graph_body: structuredClone(template.body),
    steps,
    live_started_ms: Date.now(),
  };
  runs.unshift(run);
  return run;
}

// URM-STUB(dev): mirror the API's shipped-filename ownership in the demo catalog.
const shippedTemplatePaths = Object.keys(import.meta.glob('../../../../templates/*.json'));
function templateCategory(name: string): string {
  if (
    name.startsWith('access-miro') ||
    name.startsWith('access-github') ||
    name.startsWith('access-google')
  ) {
    return 'integrations';
  }
  if (name.startsWith('access-')) {
    return 'access';
  }
  if (name === 'onboarding' || name === 'offboarding' || name.includes('boarding')) {
    return 'lifecycle';
  }
  if (name === 'password-reset' || name.includes('password') || name.includes('account')) {
    return 'accounts';
  }
  return 'custom';
}

function templateMetadata(name: string, body: ProcessBody | undefined) {
  const title = body?.launch_form?.kind === 'inline' ? body.launch_form.schema.title : undefined;
  return {
    display_title: typeof title === 'string' && title.trim() ? title.trim() : name,
    is_system: shippedTemplatePaths.some((path) => path.endsWith(`/${name}.json`)),
    category: templateCategory(name),
  };
}

function templateDetail(template: DbTemplate) {
  return {
    name: template.name,
    category: templateCategory(template.name),
    body: template.body,
    revision: template.revision,
    published: template.published,
    execution_manifest: template.execution_manifest,
    updated_at: template.updated_at,
  };
}

const templateHandlers = [
  http.delete(`${API}/templates/:name`, async ({ request, params }) => {
    const template = await authoredTemplate(request, String(params.name));
    if (template instanceof Response) return template;
    templates.splice(templates.indexOf(template), 1);
    return new HttpResponse(null, { status: 204 });
  }),
  http.get(`${API}/templates`, async ({ request }) => {
    const blocked = await guard(request, ['templates.publish', 'runs.start']);
    if (blocked) return blocked;
    if (isEmpty(request)) return HttpResponse.json(paginate([], new URL(request.url)));
    const publishedOnly =
      new URL(request.url).searchParams.get('published_only') === 'true' ||
      !permissionsFor(roleName(request)).includes('templates.publish');
    const observationId = new URL(request.url).searchParams.get('resource_observation_id');
    const observation = observationId ? mockResourceObservation(observationId) : null;
    if (observationId) {
      const denied = await guard(request, 'sources.manage');
      if (denied) return denied;
      if (!observation) return text(409, 'resource observation unavailable');
    }
    return HttpResponse.json(
      paginate(
        templates
          .filter((t) => !publishedOnly || t.published)
          .filter(
            (t) =>
              !observation ||
              Boolean(
                t.resource_context?.accepts.some(
                  (entry) =>
                    entry.resource_type === observation.ref.resource_type &&
                    entry.provider_kind === sourceById(observation.ref.source_id)?.kind,
                ),
              ),
          )
          .map((t) => ({
            name: t.name,
            ...templateMetadata(t.name, t.body),
            revision: t.revision,
            published: t.published,
            updated_at: t.updated_at,
            resource_context: t.resource_context ?? null,
          })),
        new URL(request.url),
      ),
    );
  }),
  http.get(`${API}/templates/:name/run-form`, async ({ request, params }) => {
    const template = await authorizedEntity(
      request,
      ['runs.start', 'schedules.manage'],
      String(params.name),
      templateByName,
      'процесс не найден',
    );
    if (template instanceof Response) return template;
    if (!template.published || !template.execution_manifest)
      return text(409, 'форма запуска недоступна');
    return HttpResponse.json({
      state: 'ready',
      revision: template.revision,
      schema: template.execution_manifest.launch_form,
      resource_context: template.resource_context ?? null,
    });
  }),
  http.get(`${API}/templates/:name/schedules`, async ({ request, params }) => {
    const blocked = await guard(request, 'schedules.manage');
    if (blocked) return blocked;
    return HttpResponse.json({
      items: schedules.filter((s) => s.template_name === String(params.name)),
    });
  }),
  http.post(`${API}/templates/:name/schedules`, async ({ request, params }) => {
    const input = await revisionPayload(
      authorizedEntity(
        request,
        'schedules.manage',
        String(params.name),
        templateByName,
        'процесс не найден',
      ),
      request,
      true,
    );
    if (input instanceof Response) return input;
    const { entity: template, payload: body } = input;
    if (template.resource_context || body.resource_context !== undefined)
      return text(400, 'resource context cannot be scheduled');
    if (typeof body.every_seconds !== 'number' || !Number.isInteger(body.every_seconds))
      return text(400, 'нужен целый интервал');
    if (body.every_seconds < 60 || body.every_seconds > 31_536_000) {
      return text(400, 'интервал допустим от 60 секунд до 31536000');
    }
    const schedule: Schedule & { template_id: string; template_revision: number } = {
      id: faker.string.uuid(),
      template_name: template.name,
      template_id: template.id,
      template_revision: template.revision,
      every_seconds: body.every_seconds,
      variables: (body.variables ?? {}) as RunVariables,
      enabled: typeof body.enabled === 'boolean' ? body.enabled : true,
      created_by: ADMIN_PRINCIPAL.subject,
      last_run: null,
      created_at: new Date().toISOString(),
      updated_at: new Date().toISOString(),
    };
    schedules.push(schedule);
    addAudit('template.schedule.create', `template:${template.name}`);
    return HttpResponse.json(schedule, { status: 201 });
  }),
  http.patch(`${API}/templates/:name/schedules/:id`, async ({ request, params }) => {
    const blocked = await guard(request, 'schedules.manage');
    if (blocked) return blocked;
    const schedule = schedules.find((s) => s.id === String(params.id));
    if (!schedule) return text(404, 'расписание не найдено');
    const body = (await request.json()) as { enabled: boolean };
    schedule.enabled = body.enabled;
    schedule.updated_at = new Date().toISOString();
    addAudit('template.schedule.update', `template:${schedule.template_name}`);
    return HttpResponse.json(schedule);
  }),
  http.delete(`${API}/templates/:name/schedules/:id`, async ({ request, params }) => {
    const blocked = await guard(request, 'schedules.manage');
    if (blocked) return blocked;
    const index = schedules.findIndex((s) => s.id === String(params.id));
    const schedule = schedules[index];
    if (!schedule) return text(404, 'расписание не найдено');
    addAudit('template.schedule.delete', `template:${schedule.template_name}`);
    schedules.splice(index, 1);
    return new HttpResponse(null, { status: 204 });
  }),
  http.put(`${API}/templates/:name`, async ({ request, params }) => {
    const input = await revisionPayload(authoredTemplate(request, String(params.name)), request);
    if (input instanceof Response) return input;
    const { entity: template, payload } = input;
    const body = checkedGraph(payload.body);
    if (body instanceof Response) return body;
    if (!sameContent(template.body, body)) {
      template.body = body;
      template.revision++;
      template.published = false;
      template.execution_manifest = null;
      template.updated_at = new Date().toISOString();
      addAudit('template.update', `template:${template.name}`);
    }
    return HttpResponse.json(templateDetail(template));
  }),
  http.post(`${API}/templates/:name/publish`, async ({ request, params }) => {
    const input = await revisionPayload(authoredTemplate(request, String(params.name)), request);
    if (input instanceof Response) return input;
    const { entity: template } = input;
    if (template.published) return HttpResponse.json(templateDetail(template));
    const graph = checkedGraph(template.body);
    if (graph instanceof Response) return graph;
    let manifest;
    try {
      manifest = freezeTemplate(template.body);
    } catch {
      return text(422, 'публикация невозможна: форма или действие недоступны');
    }
    template.execution_manifest = manifest;
    template.published = true;
    template.revision++;
    template.updated_at = new Date().toISOString();
    addAudit('template.publish', `template:${template.name}`);
    return HttpResponse.json(templateDetail(template));
  }),
  http.post(`${API}/templates/:name/preflight`, async ({ request, params }) => {
    const input = await runPayload(request, String(params.name));
    if (input instanceof Response) return input;
    const { payload } = input;
    const variables = record(payload.variables) ? payload.variables : {};
    const login = typeof variables.login === 'string' ? variables.login : '';
    return HttpResponse.json(
      login === 'taken'
        ? {
            valid: false,
            issues: [{ field: 'login', code: 'account_login', message: 'login is already taken' }],
          }
        : { valid: true, issues: [] },
    );
  }),
  http.post(`${API}/templates/:name/dry-run`, async ({ request, params }) => {
    const input = await runPayload(request, String(params.name));
    if (input instanceof Response) return input;
    const { template } = input;
    await delay(700);
    const steps: MockRunStep[] = template.body.nodes.map((n, i) => {
      const startedAt = new Date(Date.now() + i * 100).toISOString();
      const finishedAt = new Date(Date.now() + i * 100 + 90).toISOString();
      const inputs = Object.fromEntries(
        Object.entries(n.inputs ?? {}).map(([k, v]) => [
          k,
          typeof v === 'string' && v.startsWith('secret://') ? '[redacted]' : v,
        ]),
      );
      const outputs = { simulated: true };
      const attempt: MockRunStepAttempt = {
        id: faker.string.uuid(),
        attempt: 1,
        max_attempts: 1,
        status: 'succeeded',
        started_at: startedAt,
        finished_at: finishedAt,
        detail: 'пробный прогон: действие не выполнялось',
        inputs,
        outputs,
      };
      return {
        id: faker.string.uuid(),
        name: n.id,
        node_id: n.id,
        phase: 'execution' as const,
        form_wait_id: null,
        status: 'succeeded' as const,
        attempt: 1,
        max_attempts: 1,
        started_at: startedAt,
        finished_at: finishedAt,
        detail: 'пробный прогон: действие не выполнялось',
        inputs,
        outputs,
        attempts: [attempt],
      };
    });
    const run: DbRun = {
      id: faker.string.uuid(),
      workflow_type: 'urm.run-template',
      template_name: template.name,
      template_revision: template.revision,
      schedule_id: null,
      is_dry_run: true,
      source_id: null,
      source_name: null,
      status: 'succeeded',
      started_at: new Date().toISOString(),
      finished_at: new Date().toISOString(),
      error: null,
      payload_cleaned_at: null,
      payload_cleanup_available: true,
      payload_cleanup_unavailable_reason: null,
      cancel_requested_at: null,
      cancel_requested_by: null,
      temporal_workflow_id: `dry-run:${faker.string.alphanumeric(8)}`,
      temporal_run_id: faker.string.uuid(),
      template_run_request_id: faker.string.uuid(),
      graph_body: structuredClone(template.body),
      steps,
    };
    runs.unshift(run);
    return HttpResponse.json({ run: runSummary(run), steps });
  }),
  http.post(`${API}/templates/:name/run`, async ({ request, params }) => {
    const input = await runPayload(request, String(params.name));
    if (input instanceof Response) return input;
    const { template } = input;
    const run = newRun(template.name, false);
    return HttpResponse.json(
      {
        id: run.template_run_request_id,
        template_name: template.name,
        template_revision: template.revision,
        dry_run: false,
        status: 'pending',
        created_at: run.started_at,
        execution_manifest: structuredClone(template.execution_manifest),
      },
      { status: 202 },
    );
  }),
  http.post(`${API}/templates`, async ({ request }) => {
    const payload = await namedEntityPayload(request, 'templates.publish', 'нужно имя процесса');
    if (payload instanceof Response) return payload;
    if (templateByName(payload.name)) return text(409, 'процесс с таким именем уже есть');
    const body = checkedGraph(payload.body);
    if (body instanceof Response) return body;
    const template = {
      name: payload.name,
      id: faker.string.uuid(),
      revision: 1,
      published: false,
      body,
      execution_manifest: null,
      created_at: new Date().toISOString(),
      updated_at: new Date().toISOString(),
    };
    templates.push(template);
    addAudit('template.create', `template:${template.name}`);
    return HttpResponse.json(
      {
        name: template.name,
        ...templateMetadata(template.name, template.body),
        revision: 1,
        published: false,
        updated_at: template.updated_at,
      },
      { status: 201 },
    );
  }),
  http.get(`${API}/templates/:name`, async ({ request, params }) => {
    const template = await authoredTemplate(request, String(params.name));
    if (template instanceof Response) return template;
    return HttpResponse.json({
      name: template.name,
      category: templateCategory(template.name),
      revision: template.revision,
      published: template.published,
      body: template.body,
      execution_manifest: template.execution_manifest,
      updated_at: template.updated_at,
    });
  }),
];

/* --------------------------------- Запуски -------------------------------- */

function runSummary(run: DbRun): RunSummary {
  return {
    id: run.id,
    workflow_type: run.workflow_type,
    source_id: run.source_id,
    source_name: run.source_name,
    template_name: run.template_name,
    template_revision: run.template_revision,
    template_run_request_id: run.template_run_request_id,
    schedule_id: run.schedule_id,
    is_dry_run: run.is_dry_run,
    status: run.status,
    started_at: run.started_at,
    finished_at: run.finished_at,
    error: run.error,
    payload_cleaned_at: run.payload_cleaned_at,
    payload_cleanup_available: !run.payload_cleaned_at && run.status !== 'running',
    payload_cleanup_unavailable_reason: run.status === 'running' ? 'running' : null,
    cancel_requested_at: run.cancel_requested_at,
    cancel_requested_by: run.cancel_requested_by,
    temporal_workflow_id: run.temporal_workflow_id,
    temporal_run_id: run.temporal_run_id,
  };
}

/** Единый вход ручек запуска: право runs.read и найденный запуск. */
async function runsReadRun(request: Request, id: string): Promise<DbRun | Response> {
  const blocked = await guard(request, 'runs.read');
  if (blocked) return blocked;
  return runById(id) ?? text(404, 'запуск не найден');
}

const runHandlers = [
  http.get(`${API}/runs/:id/graph`, async ({ request, params }) => {
    const run = await runsReadRun(request, String(params.id));
    if (run instanceof Response) return run;
    const blocked = await guard(request, 'templates.publish');
    if (blocked) return blocked;
    if (run.payload_cleaned_at) return text(410, 'данные запуска удалены');
    if (!run.template_run_request_id || !run.graph_body) return text(404, 'граф недоступен');
    return HttpResponse.json({ body: run.graph_body });
  }),
  // URM-STUB(dev): synthetic UI state only; ownership/fencing is verified on Postgres.
  http.delete(`${API}/runs/:id/data`, async ({ request, params }) => {
    const blocked = await guard(request, 'runs.data.cleanup');
    if (blocked) return blocked;
    const run = runById(String(params.id));
    if (!run) return text(404, 'запуск не найден');
    const body: unknown = await request.json();
    if (
      !body ||
      typeof body !== 'object' ||
      !('confirm_run_id' in body) ||
      body.confirm_run_id !== run.id
    ) {
      return text(400, 'подтверждение запуска не совпадает');
    }
    if (run.status === 'running') return text(409, 'запуск ещё выполняется');
    if (run.payload_cleaned_at) return new HttpResponse(null, { status: 204 });
    run.payload_cleaned_at = new Date().toISOString();
    run.graph_body = null;
    run.error = null;
    for (const step of run.steps) {
      step.detail = null;
      step.inputs = null;
      step.outputs = null;
      for (const attempt of step.attempts) {
        attempt.detail = null;
        attempt.inputs = null;
        attempt.outputs = null;
      }
    }
    addAudit('run.data.cleaned', `run:${run.id}`);
    return new HttpResponse(null, { status: 204 });
  }),
  // Existing demo runs have no durable decision waits, so the canonical read is
  // an empty list. No fabricated approvals and no second mutation path: real
  // decisions and their fencing stay the backend's contract.
  http.get(`${API}/runs/:id/decisions`, async ({ request, params }) => {
    const run = await runsReadRun(request, String(params.id));
    if (run instanceof Response) return run;
    return HttpResponse.json({ items: [] });
  }),
  // Existing demo runs have no durable tool captures; never reconstruct them
  // from the lossy log fixture or claim a real external command was executed.
  http.get(`${API}/runs/:id/steps/:step_id/tools`, async ({ request, params }) => {
    const run = await runsReadRun(request, String(params.id));
    if (run instanceof Response) return run;
    const stepId = String(params.step_id);
    const step = run.steps.find((candidate) => candidate.id === stepId);
    if (!step) return text(404, 'шаг не найден');
    const attempt = Number(new URL(request.url).searchParams.get('attempt'));
    if (!Number.isInteger(attempt) || attempt < 1) return text(400, 'некорректная попытка');
    if (!step.attempts.some((item) => item.attempt === attempt))
      return text(404, 'попытка не найдена');
    return HttpResponse.json({
      run_id: run.id,
      step_id: step.id,
      attempt,
      cleaned_at: run.payload_cleaned_at,
      items: [],
    });
  }),
  http.get(`${API}/runs`, async ({ request }) => {
    const blocked = await guard(request, 'runs.read');
    if (blocked) return blocked;
    if (isEmpty(request)) return HttpResponse.json({ items: [], total: 0, limit: 25, offset: 0 });
    advanceLiveRuns();
    const url = new URL(request.url);
    const type = url.searchParams.get('workflow_type');
    const status = url.searchParams.get('status');
    const sourceId = url.searchParams.get('source_id');
    let list = [...runs].sort((a, b) => b.started_at.localeCompare(a.started_at));
    if (type) list = list.filter((r) => r.workflow_type === type);
    if (status) list = list.filter((r) => r.status === status);
    if (sourceId) list = list.filter((r) => r.source_id === sourceId);
    return HttpResponse.json(paginate(list.map(runSummary), url));
  }),
  http.get(`${API}/runs/:id/events`, async ({ request, params }) => {
    // URM-STUB(api): SSE-поток кадров open/run/step/end.
    const run = await runsReadRun(request, String(params.id));
    if (run instanceof Response) return run;
    const encoder = new TextEncoder();
    let timer: ReturnType<typeof setInterval> | undefined;
    const stream = new ReadableStream({
      start(controller) {
        const send = (event: string, data: unknown) => {
          controller.enqueue(encoder.encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`));
        };
        send('open', { lifetime_seconds: 300, poll_seconds: 2 });
        const tick = () => {
          advanceLiveRuns();
          send('run', runSummary(run));
          for (const step of run.steps) {
            if (step.status !== 'planned') send('step', step);
          }
          if (run.status !== 'running') {
            send('end', { reason: 'finished' });
            clearInterval(timer);
            controller.close();
          }
        };
        timer = setInterval(tick, 2000);
        tick();
      },
      cancel() {
        clearInterval(timer);
      },
    });
    return new HttpResponse(stream, {
      headers: { 'content-type': 'text/event-stream', 'cache-control': 'no-store' },
    });
  }),
  http.post(`${API}/runs/:id/cancel`, async ({ request, params }) => {
    const blocked = await guard(request, 'runs.cancel');
    if (blocked) return blocked;
    const run = runById(String(params.id));
    if (!run) return text(404, 'запуск не найден');
    if (run.status !== 'running') return text(409, 'отменить можно только выполняющийся запуск');
    run.cancel_requested_at = new Date().toISOString();
    run.cancel_requested_by = {
      subject: ADMIN_PRINCIPAL.subject,
      display_name: ADMIN_PRINCIPAL.display_name,
    };
    addAudit('run.cancel_requested', `run:${run.id}`);
    setTimeout(() => {
      run.status = 'canceled';
      run.finished_at = new Date().toISOString();
      run.error = 'отменён оператором; проверьте результат компенсации шагов';
      delete run.live_started_ms;
      for (const step of run.steps) {
        if (step.status === 'running') {
          step.status = 'planned';
          step.finished_at = null;
        }
      }
    }, 2500);
    return HttpResponse.json(runSummary(run));
  }),
  http.get(`${API}/runs/:id`, async ({ request, params }) => {
    advanceLiveRuns();
    const run = await runsReadRun(request, String(params.id));
    if (run instanceof Response) return run;
    return HttpResponse.json({ run: runSummary(run), steps: run.steps });
  }),
  http.get(`${API}/runs/:id/steps/:step_id/logs`, async ({ request, params }) => {
    const run = await runsReadRun(request, String(params.id));
    if (run instanceof Response) return run;
    const step = run.steps.find((candidate) => candidate.id === String(params.step_id));
    if (!step) return text(404, 'шаг не найден');
    const url = new URL(request.url);
    const attempt = Number(url.searchParams.get('attempt') ?? step.attempts.at(-1)?.attempt);
    if (!Number.isInteger(attempt) || attempt < 1) return text(400, 'некорректная попытка');
    if (!step.attempts.some((item) => item.attempt === attempt))
      return text(404, 'попытка не найдена');
    const after = Number(url.searchParams.get('after') ?? 0);
    if (!Number.isInteger(after) || after < 0) return text(400, 'некорректный курсор');
    const limitParam = Number(url.searchParams.get('limit') ?? 200);
    if (!Number.isInteger(limitParam) || limitParam < 1 || limitParam > 500)
      return text(400, 'некорректный размер страницы');
    const limit = limitParam;
    const all = run.payload_cleaned_at
      ? []
      : stepLogById(run.id, step.id, attempt, step.name).filter((row) => row.seq > after);
    const items = all.slice(0, limit);
    const has_more = all.length > items.length;
    const last = items.at(-1);
    const emptyCursor = url.searchParams.has('after') ? after : null;
    const next_after = run.payload_cleaned_at ? null : (last?.seq ?? emptyCursor);
    return HttpResponse.json({
      items,
      has_more,
      next_after,
      attempt,
      log_cleaned_at: run.payload_cleaned_at,
      output_cleaned_at: run.payload_cleaned_at,
    } satisfies RunStepLogPage);
  }),
];

/* --------------------------------- Отчёты --------------------------------- */

const reportHandlers = [
  http.get(`${API}/reports/dead-accounts`, async ({ request }) => {
    const url = await auditListQuery(request);
    if (url instanceof Response) return url;
    const days = Number(url.searchParams.get('days') ?? 90);
    const lastLogin = parseTableFilters(url.searchParams.get('filters')).lastLogin;
    const includeNever = url.searchParams.get('never_logged_in') === 'true';
    const sourceId = url.searchParams.get('source_id');
    const items: DeadAccount[] = accounts
      .filter((a) => a.enabled)
      .filter((a) => (sourceId ? a.source_id === sourceId : true))
      .filter((a) => {
        if (lastLogin && !matchesTableFilter(a.last_login_at, lastLogin, 'date')) return false;
        if (!a.last_login_at) return includeNever;
        const inactive = (Date.now() - new Date(a.last_login_at).getTime()) / 86_400_000;
        return inactive >= days;
      })
      .map((a) => {
        const person = a.person_id ? personById(a.person_id) : null;
        const attributes = a.attributes;
        return {
          account_id: a.id,
          login: a.login,
          external_id: a.external_id,
          display_name:
            typeof a.attributes.displayName === 'string' ? a.attributes.displayName : null,
          person_id: person?.id ?? null,
          person_name: person?.display_name ?? null,
          source_id: a.source_id,
          source_name: a.source_name,
          last_login_at: a.last_login_at,
          days_inactive: a.last_login_at
            ? Math.floor((Date.now() - new Date(a.last_login_at).getTime()) / 86_400_000)
            : null,
          never_logged_in: a.never_logged_in,
          password_changed_at:
            typeof attributes.password_changed_at === 'string'
              ? attributes.password_changed_at
              : null,
          account_expires_at:
            typeof attributes.account_expires_at === 'string'
              ? attributes.account_expires_at
              : null,
          locked_at: typeof attributes.locked_at === 'string' ? attributes.locked_at : null,
          bad_password_count:
            typeof attributes.bad_password_count === 'number'
              ? attributes.bad_password_count
              : null,
          password_must_change:
            typeof attributes.password_must_change === 'boolean'
              ? attributes.password_must_change
              : null,
        };
      });
    return HttpResponse.json(reportPage(items, url));
  }),
  http.get(`${API}/reports/access-grants`, async ({ request }) => {
    const url = await auditListQuery(request);
    if (url instanceof Response) return url;
    const state = url.searchParams.get('state');
    const sourceId = url.searchParams.get('source_id');
    if (state && state !== 'approaching' && state !== 'overdue' && state !== 'expired_revoked')
      return text(400, 'Недопустимое состояние отчёта');
    const now = Date.now();
    const classified: AccessGrantReportItem[] = [];
    for (const grant of grants) {
      const classification = reportState(grant, now);
      if (
        !classification ||
        (sourceId && grant.source_id !== sourceId) ||
        (state && classification !== state)
      )
        continue;
      classified.push(toGrantReportItem(grant, classification));
    }
    return HttpResponse.json(reportPage(classified, url));
  }),
];

/* ---------------------------------- Аудит --------------------------------- */

function filterAudit(url: URL): AuditEvent[] {
  const action = url.searchParams.get('action');
  const actor = url.searchParams.get('actor');
  const filters = parseTableFilters(url.searchParams.get('filters'));
  let list = auditEvents.filter(
    (event) =>
      (!filters.time || matchesTableFilter(event.occurred_at, filters.time, 'date')) &&
      (!filters.event || matchesTableFilter(event.action, filters.event, 'select')) &&
      (!filters.actor || matchesTableFilter(event.actor?.display_name, filters.actor, 'text')) &&
      (!filters.object || matchesTableFilter(event.target, filters.object, 'text')),
  );
  if (action) list = list.filter((e) => e.action === action);
  if (actor) list = list.filter((e) => e.actor?.subject.includes(actor));
  return list;
}

const auditHandlers = [
  http.get(`${API}/audit/events`, async ({ request }) => {
    const url = await auditListQuery(request);
    if (url instanceof Response) return url;
    const personId = url.searchParams.get('person_id');
    let list = filterAudit(url);
    if (personId) {
      const blocked =
        (await guard(request, 'people.read')) ?? (await guard(request, 'access.read'));
      if (blocked) return blocked;
      const ids = new Set(grantsOf(personId).map((grant) => grant.id));
      list = list.flatMap((event): AuditEvent[] => {
        if (event.action.startsWith('person.') && event.target === personId) return [event];
        if (event.action.startsWith('access.grant.') && ids.has(event.target))
          return [{ ...event, grant_id: event.target }];
        return [];
      });
    }
    const limit = Math.min(Number(url.searchParams.get('limit') ?? 50), 200);
    const offset = Number(url.searchParams.get('offset') ?? 0);
    return HttpResponse.json({ items: list.slice(offset, offset + limit), total: list.length });
  }),
  http.get(`${API}/audit/export`, async ({ request }) => {
    const blocked = await guard(request, 'audit.read');
    if (blocked) return blocked;
    const url = new URL(request.url);
    const list = filterAudit(url);
    const format = url.searchParams.get('format') ?? 'json';
    if (format === 'csv') {
      const rows = [
        'id,action,target,occurred_at,actor_subject',
        ...list.map(
          (e) => `${e.id},${e.action},${e.target},${e.occurred_at},${e.actor?.subject ?? ''}`,
        ),
      ];
      return new HttpResponse(rows.join('\n'), { headers: { 'content-type': 'text/csv' } });
    }
    return new HttpResponse(JSON.stringify(list, null, 2), {
      headers: { 'content-type': 'application/json' },
    });
  }),
];

/* -------------------------------- Настройки ------------------------------- */

const ROLE_NAME_PATTERN = /^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$/;

function rolePermissionList(value: unknown): string[] | null {
  if (!Array.isArray(value) || value.length === 0) return null;
  if (value.some((permission) => typeof permission !== 'string')) return null;
  return [...new Set(value as string[])].sort((a, b) => a.localeCompare(b));
}

const settingsHandlers = [
  http.get(`${API}/settings/group-role-mappings`, async ({ request }) => {
    const blocked = await guard(request, 'settings.manage');
    if (blocked) return blocked;
    return HttpResponse.json(groupRoleMappings);
  }),
  http.put(`${API}/settings/group-role-mappings`, async ({ request }) => {
    const blocked = await guard(request, 'settings.manage');
    if (blocked) return blocked;
    const parsed = groupRoleMappingsSchema.safeParse(await request.json());
    if (!parsed.success) {
      const noAdmin = parsed.error.issues.some(
        (issue) => issue.message === 'Нужна хотя бы одна группа администраторов',
      );
      return text(noAdmin ? 409 : 400, parsed.error.issues[0]?.message ?? 'Некорректные данные');
    }
    if (parsed.data.some((mapping) => !allRoles().some((role) => role.name === mapping.role))) {
      return text(400, 'неизвестная роль');
    }
    replaceGroupRoleMappings(parsed.data);
    addAudit('settings.group_role_mapping.set', 'settings:group-role-mappings');
    return HttpResponse.json(groupRoleMappings);
  }),
  http.get(`${API}/settings/roles`, async ({ request }) => {
    const blocked = await guard(request, 'settings.manage');
    if (blocked) return blocked;
    return HttpResponse.json(allRoles());
  }),
  http.post(`${API}/settings/roles`, async ({ request }) => {
    const blocked = await guard(request, 'settings.manage');
    if (blocked) return blocked;
    const body = (await request.json()) as { name?: unknown; permissions?: unknown };
    const name = typeof body.name === 'string' ? body.name.trim() : '';
    if (!ROLE_NAME_PATTERN.test(name) || name.length < 2 || name.length > 64) {
      return text(400, 'некорректное имя роли');
    }
    if (allRoles().some((role) => role.name === name)) {
      return text(409, 'роль уже существует');
    }
    const permissions = rolePermissionList(body.permissions);
    const actorPermissions = permissionsFor(roleName(request));
    if (!permissions || permissions.some((permission) => !actorPermissions.includes(permission))) {
      return text(400, 'недопустимые доступы');
    }
    const role = { name, permissions, builtin: false };
    customRoles.push(role);
    addAudit('settings.role.create', name);
    return HttpResponse.json(role, { status: 201 });
  }),
  http.put(`${API}/settings/roles/:name`, async ({ request, params }) => {
    const blocked = await guard(request, 'settings.manage');
    if (blocked) return blocked;
    const name = String(params.name);
    const role = allRoles().find((item) => item.name === name);
    if (!role) return text(404, 'роль не найдена');
    if (role.builtin) return text(400, 'системную роль нельзя изменить');
    const body = (await request.json()) as { permissions?: unknown };
    const permissions = rolePermissionList(body.permissions);
    const allowed = new Set([...permissionsFor(roleName(request)), ...role.permissions]);
    if (!permissions || permissions.some((permission) => !allowed.has(permission))) {
      return text(400, 'недопустимые доступы');
    }
    role.permissions = permissions;
    addAudit('settings.role.update', name);
    return HttpResponse.json(role);
  }),
  http.delete(`${API}/settings/roles/:name`, async ({ request, params }) => {
    const blocked = await guard(request, 'settings.manage');
    if (blocked) return blocked;
    const name = String(params.name);
    const index = customRoles.findIndex((role) => role.name === name);
    if (index < 0) {
      const exists = allRoles().some((item) => item.name === name);
      return exists ? text(400, 'системную роль нельзя удалить') : text(404, 'роль не найдена');
    }
    if (groupRoleMappings.some((mapping) => mapping.role === name)) {
      return text(409, 'роль назначена группе');
    }
    customRoles.splice(index, 1);
    addAudit('settings.role.delete', name);
    return new HttpResponse(null, { status: 204 });
  }),
];

/* -------------------------------- Служебное ------------------------------- */

const serviceHandlers = [
  http.get('/healthz', () => new HttpResponse('ok')),
  http.get('/readyz', () => new HttpResponse('ok')),
  http.get('/version', () =>
    HttpResponse.json({
      name: 'urm',
      version: '0.9.4',
      revision: 'f3c1a9e',
      built_at: '2026-09-18T11:24:00Z',
    }),
  ),
];

export const handlers = [
  http.get(`${API}/branding`, () =>
    HttpResponse.json(brandingFixture, { headers: { 'cache-control': 'no-store' } }),
  ),
  http.get(`${API}/branding/:version/:asset`, ({ params }) => {
    if (
      params.version !== brandingFixture.version ||
      !['logo', 'favicon'].includes(String(params.asset))
    ) {
      return new HttpResponse(null, { status: 404, headers: { 'cache-control': 'no-store' } });
    }
    return new HttpResponse(defaultLogo, {
      headers: {
        'content-type': 'image/svg+xml',
        'x-content-type-options': 'nosniff',
        'cache-control': 'public, max-age=31536000, immutable',
      },
    });
  }),
  ...tokenHandlers,
  ...authHandlers,
  ...grantHandlers,
  ...peopleHandlers,
  ...sourceHandlers,
  ...sourceResourceHandlers(guard),
  ...resourceOperationHandlers(guard),
  ...resourceGrantHandlers(guard),
  ...principalDirectoryHandlers(guard),
  ...secretHandlers,
  ...formHandlers,
  ...templateHandlers,
  ...runHandlers,
  ...reportHandlers,
  ...auditHandlers,
  ...settingsHandlers,
  ...serviceHandlers,
];
