import { request, requestBlob, apiUrl } from './http';
import { traceHeaders } from './trace';
import { z } from 'zod';

const immutableExternalId = z.string().refine((value) => value.trim().length > 0);
const externalIdentity = z.object({ external_id: immutableExternalId });
const accountIdentity = externalIdentity.extend({ groups: z.array(externalIdentity) });
const grantIdentity = z.object({ group_external_id: immutableExternalId });
const accessIdentity = z.object({
  account_external_id: immutableExternalId,
  group_external_id: immutableExternalId,
  grant: grantIdentity.nullable(),
});
const reportIdentity = z.object({
  account_external_id: immutableExternalId,
  group_external_id: immutableExternalId,
});

function validateIdentity<T>(value: T, schema: z.ZodType): T {
  schema.parse(value);
  return value;
}

const retentionDays = z.number().int().min(1).max(36500).nullable();
const retentionInput = z.object({
  expected_revision: z.number().int().nonnegative(),
  enabled: z.boolean(),
  payload_days: retentionDays,
  log_days: retentionDays,
  output_days: retentionDays,
});
const retentionPolicy = retentionInput.omit({ expected_revision: true }).extend({
  revision: z.number().int().nonnegative(),
  updated_at: z.iso.datetime({ offset: true }),
  batch_limit: z.number().int().positive(),
  interval_seconds: z.number().int().positive(),
});
const retentionPreview = z.object({
  policy_revision: z.number().int().nonnegative(),
  as_of: z.iso.datetime({ offset: true }),
  candidate_runs: z.number().int().nonnegative(),
  payload_runs: z.number().int().nonnegative(),
  log_runs: z.number().int().nonnegative(),
  output_runs: z.number().int().nonnegative(),
  batch_limit: z.number().int().positive(),
  has_more: z.boolean(),
});
const retentionHistory = z.object({
  items: z.array(
    z.object({
      id: z.uuid(),
      policy_revision: z.number().int().nonnegative(),
      started_at: z.iso.datetime({ offset: true }),
      finished_at: z.iso.datetime({ offset: true }),
      status: z.enum(['completed', 'partial', 'failed']),
      selected_runs: z.number().int().nonnegative(),
      cleaned_runs: z.number().int().nonnegative(),
      failed_runs: z.number().int().nonnegative(),
    }),
  ),
  has_more: z.boolean(),
});
export type RetentionInput = z.infer<typeof retentionInput>;
export type RetentionPolicy = z.infer<typeof retentionPolicy>;
export type RetentionPreview = z.infer<typeof retentionPreview>;
export const getRetention = async () =>
  retentionPolicy.parse(await request<unknown>('/settings/retention'));
export const putRetention = async (body: RetentionInput) =>
  retentionPolicy.parse(
    await request<unknown>('/settings/retention', {
      method: 'PUT',
      body: retentionInput.parse(body),
    }),
  );
export const previewRetention = async (body: RetentionInput) =>
  retentionPreview.parse(
    await request<unknown>('/settings/retention/preview', {
      method: 'POST',
      body: retentionInput.parse(body),
    }),
  );
export const getRetentionHistory = async () =>
  retentionHistory.parse(await request<unknown>('/settings/retention/history'));

const apiTokenSummary = z.object({
  id: z.uuid(),
  name: z.string(),
  permissions: z.array(z.string()),
  created_at: z.iso.datetime({ offset: true }),
  expires_at: z.iso.datetime({ offset: true }).nullable(),
  revoked_at: z.iso.datetime({ offset: true }).nullable(),
  last_used_at: z.iso.datetime({ offset: true }).nullable(),
});
const createdApiToken = apiTokenSummary
  .omit({ revoked_at: true, last_used_at: true })
  .extend({ token: z.string() });
export type ApiTokenSummary = z.infer<typeof apiTokenSummary>;
export type CreatedApiToken = z.infer<typeof createdApiToken>;
export interface CreateApiTokenInput {
  name: string;
  permissions: string[];
  expires_at?: string | null;
}

export const listApiTokens = async (): Promise<ApiTokenSummary[]> =>
  z.array(apiTokenSummary).parse(await request<unknown>('/tokens'));

export const createApiToken = async (body: CreateApiTokenInput): Promise<CreatedApiToken> =>
  createdApiToken.parse(
    await request<unknown>('/tokens', {
      method: 'POST',
      body,
    }),
  );

export const revokeApiToken = async (id: string): Promise<void> => {
  await request<unknown>(`/tokens/${id}`, { method: 'DELETE' });
};
import { isProcessBody } from '@/lib/process-graph';
import type { Components, Paths } from './generated/schema';
import type { MessageKey } from '@/i18n/messages';
import type { ResourceLaunchInput } from './resource-types';
export { subscribeRunEvents } from './run-events';
export {
  createResourceBatch,
  getResourceBatch,
  confirmResourceBatch,
  stopResourceBatch,
  retryResourceBatch,
} from './resource-batches';
import type {
  AccessGrant,
  AccessInventoryPage,
  Branding,
  BrandingInput,
  AccessGrantReportItem,
  ActionDefinition,
  AuditEvent,
  Collection,
  DeadAccount,
  DirectoryGroup,
  FormDetail,
  FormSummary,
  GroupRoleMapping,
  Me,
  Page,
  PersonCreateRequest,
  PersonDetail,
  PersonRequest,
  PersonSummary,
  PreflightResult,
  ProcessBody,
  Provider,
  RoleDefinition,
  RunDetail,
  RunGraph,
  RunDecision,
  RunDecisionList,
  RunDecisionSubmission,
  RunFormWait,
  RunFormSubmission,
  RunForm,
  RunVariables,
  RunStepLogPage,
  RunToolResultPage,
  RunSummary,
  Schedule,
  Secret,
  Source,
  Template,
  TemplateListItem,
  VersionInfo,
  NotificationItem,
  NotificationList,
  NotificationRecipientList,
} from './types';

export const listNotifications = (query: {
  unread_only?: boolean;
  limit?: number;
  offset?: number;
}) => request<NotificationList>('/notifications', { query });
export const markNotificationRead = (id: string) =>
  request<NotificationItem>(`/notifications/${encodeURIComponent(id)}/read`, { method: 'POST' });
export const listNotificationRecipients = (query: {
  search?: string;
  limit?: number;
  ids?: string;
}) => request<NotificationRecipientList>('/notifications/recipients', { query });

/* ------------------------------- Вход и права ------------------------------ */

// URM-STUB(api): GET /api/auth/me — профиль и права текущего пользователя.
export const getMe = () => request<Me>('/auth/me');

export const loginUrl = () => apiUrl('/auth/login');

export const getAuthMethods = async () =>
  z
    .object({ oidc: z.boolean(), local: z.boolean() })
    .parse(await request<unknown>('/auth/methods'));
const getAuthCsrf = async () =>
  z.object({ csrf_token: z.uuid() }).parse(await request<unknown>('/auth/csrf'));
export const loginLocal = async (credentials: { username: string; password: string }) => {
  const challenge = await getAuthCsrf();
  await request<undefined>('/auth/local/login', {
    method: 'POST',
    body: { ...credentials, ...challenge },
  });
};

const brandingColor = z.string().regex(/^#[0-9a-f]{6}$/);
const brandingSchema = z.object({
  light_primary: brandingColor,
  dark_primary: brandingColor,
  light_foreground: brandingColor,
  dark_foreground: brandingColor,
  version: z.uuid(),
  custom_logo: z.boolean(),
  custom_favicon: z.boolean(),
  logo_url: z.string().regex(/^\/api\/branding\/[0-9a-f-]{36}\/logo$/),
  favicon_url: z.string().regex(/^\/api\/branding\/[0-9a-f-]{36}\/favicon$/),
});
export const getBranding = async (): Promise<Branding> =>
  brandingSchema.parse(await request<unknown>('/branding'));
export const putBranding = async (body: BrandingInput): Promise<Branding> =>
  brandingSchema.parse(await request<unknown>('/settings/branding', { method: 'PUT', body }));
export const resetBranding = async (): Promise<Branding> =>
  brandingSchema.parse(await request<unknown>('/settings/branding', { method: 'DELETE' }));

// URM-STUB(api): POST /api/auth/logout — 204.
export const logout = async () => {
  const challenge = await getAuthCsrf();
  return request<undefined>('/auth/logout', { method: 'POST', body: challenge });
};

/* ---------------------------------- Люди ---------------------------------- */

const noAsciiControl = (value: string) =>
  !Array.from(value).some((character) => {
    const code = character.codePointAt(0);
    return code !== undefined && (code < 32 || code === 127);
  });
// Сообщения схем — ключи словаря i18n: форма переводит их на активный язык.
const personName = (required: MessageKey) =>
  z
    .string()
    .trim()
    .min(1, required)
    .max(100, 'valMax100' satisfies MessageKey)
    .regex(/^[^,+"\\<>;=]+$/, 'valNameDirectoryChars' satisfies MessageKey)
    .refine(noAsciiControl, 'valNameControlChars' satisfies MessageKey);
export const createPersonSchema = z.object({
  source_name: z
    .string()
    .trim()
    .min(1, 'valSourceRequired' satisfies MessageKey)
    .max(255, 'valMax255' satisfies MessageKey)
    .refine(noAsciiControl, 'valSourceControlChars' satisfies MessageKey),
  login: z
    .string()
    .trim()
    .min(1, 'valLoginRequired' satisfies MessageKey)
    .max(64, 'valMax64' satisfies MessageKey)
    .regex(/^[a-zA-Z0-9._-]+$/, 'valLoginChars' satisfies MessageKey),
  given_name: personName('valGivenNameRequired'),
  surname: personName('valSurnameRequired'),
  mail: z
    .string()
    .trim()
    .min(1, 'valMailRequired' satisfies MessageKey)
    .max(254, 'valMax254' satisfies MessageKey)
    .regex(
      /^[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}$/,
      'valMailFormat' satisfies MessageKey,
    ),
  password: z.string().optional(),
});

// URM-STUB(api): GET /api/people — список людей с поиском и пагинацией.
type ListPeopleQuery = NonNullable<Paths['/api/people']['get']['parameters']['query']> & {
  filters?: string | undefined;
};
export const listPeople = (query: ListPeopleQuery) =>
  request<Page<PersonSummary>>('/people', { query });

// URM-STUB(api): GET /api/people/{id} — карточка человека.
export const getPerson = async (id: string) =>
  validateIdentity(
    await request<PersonDetail>(`/people/${id}`),
    z.object({ accounts: z.array(accountIdentity) }),
  );

// URM-STUB(api): POST /api/people — 202, заявка на создание.
export const createPerson = (body: PersonCreateRequest) =>
  request<Components['schemas']['PersonCreateRequest']>('/people', {
    method: 'POST',
    body: createPersonSchema.parse(body),
  });

// URM-STUB(api): GET /api/people/requests/{id} — карточка заявки: и таблица
// согласования, и прежняя заявка на создание; опрос состояния после POST.
export const getPersonRequest = (id: string) =>
  request<PersonRequest>(`/people/requests/${encodeURIComponent(id)}`);

// URM-STUB(api): GET /api/people/requests — очередь согласования: автор видит
// свои заявки, держатель people.approve — все, с фильтром по состоянию.
type ListPersonRequestsQuery = NonNullable<
  Paths['/api/people/requests']['get']['parameters']['query']
> & { filters?: string | undefined };
export const listPersonRequests = (query: ListPersonRequestsQuery) =>
  request<Page<PersonRequest>>('/people/requests', { query });

// URM-STUB(api): POST /api/people/requests/{id}/approve — только people.approve.
export const approvePersonRequest = (id: string, reason?: string) =>
  request<PersonRequest>(`/people/requests/${encodeURIComponent(id)}/approve`, {
    method: 'POST',
    body: { reason },
  });

// URM-STUB(api): POST /api/people/requests/{id}/reject — причина обязательна.
export const rejectPersonRequest = (id: string, reason: string) =>
  request<PersonRequest>(`/people/requests/${encodeURIComponent(id)}/reject`, {
    method: 'POST',
    body: { reason },
  });

// URM-STUB(api): POST /api/people/{id}/retire — необратимо, запускает офбординг.
export const retirePerson = (id: string, reason?: string) =>
  request<Components['schemas']['PersonRetirement']>(`/people/${encodeURIComponent(id)}/retire`, {
    method: 'POST',
    body: { reason },
  });

/* --------------------------------- Доступы -------------------------------- */

type AccessInventoryQuery = NonNullable<Paths['/api/access']['get']['parameters']['query']>;
export const listAccess = async (
  query: {
    [K in keyof AccessInventoryQuery]?: AccessInventoryQuery[K] | undefined;
  } & { filters?: string | undefined },
) =>
  validateIdentity(
    await request<AccessInventoryPage>('/access', { query }),
    z.object({ items: z.array(accessIdentity) }),
  );

// URM-STUB(api): GET /api/people/{id}/grants
export const listGrants = async (personId: string) =>
  validateIdentity(
    await listAll<AccessGrant>(`/people/${encodeURIComponent(personId)}/grants`),
    z.array(grantIdentity),
  );

export const checkAccessEligibility = (body: Components['schemas']['AccessEligibilityInput']) =>
  request<Components['schemas']['AccessEligibility']>('/access/eligibility', {
    method: 'POST',
    body,
  });

export const listGrantNotices = (personId: string, gid: string, after?: string) =>
  request<Components['schemas']['GrantNoticeDeliveryPage']>(
    `/people/${encodeURIComponent(personId)}/grants/${encodeURIComponent(gid)}/notices`,
    after ? { query: { after } } : undefined,
  );

/* --------------------------- Источники и секреты -------------------------- */

export {
  readResource,
  planResourceOperation,
  getResourceOperation,
  executeResourceOperation,
  listResourceGrants,
  putResourceGrant,
  deleteResourceGrant,
  listPrincipalOptions,
} from './resources';

// URM-STUB(api): GET /api/sources
export const listSources = () => request<Source[]>('/sources');
export const listGroupSources = async () =>
  z
    .array(z.object({ id: z.uuid(), name: z.string() }))
    .parse(await request<unknown>('/sources/groups/choices'));

// URM-STUB(api): POST /api/sources
export const createSource = (body: {
  name: string;
  kind: string;
  config: Record<string, unknown>;
  requires_person_approval?: boolean;
}) => request<Source>('/sources', { method: 'POST', body });

// URM-STUB(api): PUT /api/sources/{name}
export const updateSource = (
  name: string,
  body: { kind: string; config: Record<string, unknown>; requires_person_approval?: boolean },
) =>
  request<Source>(`/sources/${encodeURIComponent(name)}`, {
    method: 'PUT',
    body: { ...body, name },
  });

// URM-STUB(api): DELETE /api/sources/{name}
export const deleteSource = (name: string) =>
  request<undefined>(`/sources/${encodeURIComponent(name)}`, { method: 'DELETE' });

// URM-STUB(api): POST /api/sources/{name}/sync — 202 или 409 «уже запрошена».
export const syncSource = (name: string) =>
  request<Components['schemas']['SourceSyncRequest']>(`/sources/${encodeURIComponent(name)}/sync`, {
    method: 'POST',
  });

// URM-STUB(api): GET /api/providers — схемы конфигурации источников.
export const listProviders = () => request<Provider[]>('/providers');

// URM-STUB(api): GET /api/sources/{name}/groups — группы того же источника, что и учётка.
export const listSourceGroups = async (
  name: string,
  query: {
    q?: string | undefined;
    limit?: number | undefined;
    offset?: number | undefined;
    managed_only?: boolean;
  } = {},
) =>
  validateIdentity(
    await request<Page<DirectoryGroup>>(`/sources/${encodeURIComponent(name)}/groups`, { query }),
    z.object({ items: z.array(externalIdentity) }),
  );

// URM-STUB(api): GET /api/secrets
export const listSecrets = () => request<Secret[]>('/secrets');

// URM-STUB(api): POST /api/secrets — значение не возвращается никогда.
export const createSecret = (body: { name: string; value: string }) =>
  request<Secret>('/secrets', { method: 'POST', body });

// URM-STUB(api): DELETE /api/secrets/{name}
export const deleteSecret = (name: string) =>
  request<undefined>(`/secrets/${encodeURIComponent(name)}`, { method: 'DELETE' });

/* ------------------------------- Каталог форм ----------------------------- */

type ListFormsQuery = NonNullable<Paths['/api/forms']['get']['parameters']['query']> & {
  filters?: string | undefined;
};
type CreateFormBody = NonNullable<
  Paths['/api/forms']['post']['requestBody']
>['content']['application/json'];
interface UpdateFormBody {
  schema: Record<string, unknown>;
  expected_revision: number;
}
interface PublishFormBody {
  expected_revision: number;
}

export const listForms = (query: ListFormsQuery) =>
  request<Collection<FormSummary>>('/forms', { query });
export const createForm = (body: CreateFormBody) =>
  request<FormDetail>('/forms', { method: 'POST', body });
export const getForm = (name: string) => request<FormDetail>(`/forms/${encodeURIComponent(name)}`);
export const updateForm = (name: string, body: UpdateFormBody) =>
  request<FormDetail>(`/forms/${encodeURIComponent(name)}`, { method: 'PUT', body });
export const publishForm = (name: string, body: PublishFormBody) =>
  request<FormDetail>(`/forms/${encodeURIComponent(name)}/publish`, { method: 'POST', body });

/* -------------------------------- Процессы -------------------------------- */

// URM-STUB(api): GET /api/templates
export const listTemplates = (
  query: { published_only?: boolean; resource_observation_id?: string } = {},
) => listAll<TemplateListItem>('/templates', query);

// URM-STUB(api): GET /api/templates/{name}
export const getTemplate = (name: string) =>
  request<Template>(`/templates/${encodeURIComponent(name)}`);

// URM-STUB(api): POST /api/templates
export const renameGraphNode = async (
  body: ProcessBody,
  node_id: string,
  next_id: string,
  signal: AbortSignal,
) => {
  const response = await request<unknown>('/templates/graph/rename-node', {
    method: 'POST',
    body: { body, node_id, next_id },
    signal,
  });
  const renamed = z.object({ body: z.custom<ProcessBody>(isProcessBody) }).parse(response).body;
  if (
    !renamed.nodes.some((node) => node.id === next_id) ||
    renamed.nodes.some((node) => node.id === node_id)
  )
    throw new Error('Invalid renamed graph identity');
  return renamed;
};

export const createTemplate = (body: { name: string; body: ProcessBody }) =>
  request<TemplateListItem>('/templates', { method: 'POST', body });

export const updateTemplate = (name: string, body: ProcessBody, expected_revision: number) =>
  request<Template>(`/templates/${encodeURIComponent(name)}`, {
    method: 'PUT',
    body: { body, expected_revision },
  });

// URM-STUB(api): POST /api/templates/{name}/publish — необратимо.
export const previewTemplatePins = async (name: string, expected_revision: number) =>
  z
    .object({
      revision: z.number().int().nonnegative(),
      changed: z.boolean(),
      candidate_fingerprint: z.string().regex(/^[0-9a-f]{64}$/),
    })
    .parse(
      await request<unknown>(`/templates/${encodeURIComponent(name)}/publish/preview`, {
        method: 'POST',
        body: { expected_revision },
      }),
    );

export const publishTemplate = (
  name: string,
  expected_revision: number,
  refresh?: { refresh_pins: true; expected_manifest_fingerprint: string },
) =>
  request<Template>(`/templates/${encodeURIComponent(name)}/publish`, {
    method: 'POST',
    body: { expected_revision, ...refresh },
  });

// URM-STUB(api): GET /api/actions — manifest schemas from the worker catalogue.
export const listActions = () => request<ActionDefinition[]>('/actions');

// URM-STUB(api): GET /api/templates/{name}/run-form
export const getRunForm = (name: string) =>
  request<RunForm>(`/templates/${encodeURIComponent(name)}/run-form`);

// URM-STUB(api): POST /api/templates/{name}/run — 202.
export const runTemplate = (
  name: string,
  variables: RunVariables,
  expectedRevision: number,
  resourceContext?: ResourceLaunchInput,
) =>
  request<Components['schemas']['TemplateRunRequest']>(
    `/templates/${encodeURIComponent(name)}/run`,
    {
      method: 'POST',
      body: {
        variables,
        expected_revision: expectedRevision,
        ...(resourceContext ? { resource_context: resourceContext } : {}),
      },
    },
  );

// URM-STUB(api): POST /api/templates/{name}/dry-run — без побочных эффектов.
export const dryRunTemplate = (
  name: string,
  variables: RunVariables,
  expectedRevision: number,
  resourceContext?: ResourceLaunchInput,
) =>
  request<RunDetail>(`/templates/${encodeURIComponent(name)}/dry-run`, {
    method: 'POST',
    body: {
      variables,
      expected_revision: expectedRevision,
      ...(resourceContext ? { resource_context: resourceContext } : {}),
    },
  });

// URM-STUB(api): POST /api/templates/{name}/preflight — проверка до запуска.
export const preflightTemplate = (
  name: string,
  variables: RunVariables,
  expectedRevision: number,
  resourceContext?: ResourceLaunchInput,
) =>
  request<PreflightResult>(`/templates/${encodeURIComponent(name)}/preflight`, {
    method: 'POST',
    body: {
      variables,
      expected_revision: expectedRevision,
      ...(resourceContext ? { resource_context: resourceContext } : {}),
    },
  });

// URM-STUB(api): GET /api/templates/{name}/schedules
export const listSchedules = async (name: string) =>
  (await request<{ items: Schedule[] }>(`/templates/${encodeURIComponent(name)}/schedules`)).items;

// URM-STUB(api): POST /api/templates/{name}/schedules
export const createSchedule = (
  name: string,
  body: {
    every_seconds: number;
    variables: RunVariables;
    expected_revision: number;
    enabled?: boolean | undefined;
  },
) =>
  request<Schedule>(`/templates/${encodeURIComponent(name)}/schedules`, { method: 'POST', body });

// URM-STUB(api): PATCH /api/templates/{name}/schedules/{id}
export const toggleSchedule = (name: string, id: string, enabled: boolean) =>
  request<Schedule>(`/templates/${encodeURIComponent(name)}/schedules/${encodeURIComponent(id)}`, {
    method: 'PATCH',
    body: { enabled },
  });

// URM-STUB(api): DELETE /api/templates/{name}/schedules/{id}
export const deleteSchedule = (name: string, id: string) =>
  request<undefined>(`/templates/${encodeURIComponent(name)}/schedules/${encodeURIComponent(id)}`, {
    method: 'DELETE',
  });

/* --------------------------------- Запуски -------------------------------- */

// URM-STUB(api): GET /api/runs
export const listRuns = (query: {
  workflow_type?: string | undefined;
  template_name?: string | undefined;
  filters?: string | undefined;
  status?: string | undefined;
  source_id?: string | undefined;
  temporal_run_id?: string | undefined;
  limit?: number | undefined;
  offset?: number | undefined;
}) => request<Collection<RunSummary>>('/runs', { query });

// URM-STUB(api): GET /api/runs/{id}
export const getRun = (id: string) => request<RunDetail>(`/runs/${id}`);

export const getRunGraph = async (id: string): Promise<RunGraph> => {
  const response = await request<unknown>(`/runs/${encodeURIComponent(id)}/graph`);
  return z.object({ body: z.custom<ProcessBody>(isProcessBody) }).parse(response);
};
export const getRunFormWait = (runId: string, waitId: string) =>
  request<RunFormWait>(`/runs/${encodeURIComponent(runId)}/forms/${encodeURIComponent(waitId)}`);
export const submitRunForm = (runId: string, waitId: string, body: RunFormSubmission) =>
  request<RunFormWait>(`/runs/${encodeURIComponent(runId)}/forms/${encodeURIComponent(waitId)}`, {
    method: 'POST',
    body,
  });

// URM-STUB(api): GET /api/runs/{id}/decisions — ожидания approval/pause вместе с
// серверным `allowed_actions` для текущего человека.
export const getRunDecisions = (runId: string) =>
  request<RunDecisionList>(`/runs/${encodeURIComponent(runId)}/decisions`);

// URM-STUB(api): POST /api/runs/{id}/decisions/{wait_id} — только runs.decide и
// назначение согласующего; `decision_id` делает повтор безопасным.
export const submitRunDecision = (runId: string, waitId: string, body: RunDecisionSubmission) =>
  request<RunDecision>(
    `/runs/${encodeURIComponent(runId)}/decisions/${encodeURIComponent(waitId)}`,
    { method: 'POST', body },
  );

export const cleanupRunData = (runId: string) =>
  request<undefined>(`/runs/${encodeURIComponent(runId)}/data`, {
    method: 'DELETE',
    body: {
      confirm_run_id: runId,
    } satisfies Paths['/api/runs/{id}/data']['delete']['requestBody']['content']['application/json'],
  });

// URM-STUB(api): GET /api/runs/{id}/events — SSE.

// URM-STUB(api): POST /api/runs/{id}/cancel — только для running.
export const cancelRun = (id: string) =>
  request<Components['schemas']['RunSummary']>(`/runs/${encodeURIComponent(id)}/cancel`, {
    method: 'POST',
  });

type StepLogsQuery = NonNullable<
  Paths['/api/runs/{id}/steps/{step_id}/logs']['get']['parameters']['query']
>;
// URM-STUB(api): GET /api/runs/{id}/steps/{step_id}/logs — страница лога попытки
// шага за runs.read, с курсором after и пределом 1..500.
export const getRunStepLogs = (
  runId: string,
  stepId: string,
  query: StepLogsQuery,
  signal?: AbortSignal,
) =>
  request<RunStepLogPage>(
    `/runs/${encodeURIComponent(runId)}/steps/${encodeURIComponent(stepId)}/logs`,
    signal ? { query, signal } : { query },
  );

type StepToolsQuery = NonNullable<
  Paths['/api/runs/{id}/steps/{step_id}/tools']['get']['parameters']['query']
>;
const stepToolsPath = (runId: string, stepId: string) =>
  `/runs/${encodeURIComponent(runId)}/steps/${encodeURIComponent(stepId)}/tools`;

export const getRunToolResults = (
  runId: string,
  stepId: string,
  query: StepToolsQuery,
  signal?: AbortSignal,
) =>
  request<RunToolResultPage>(stepToolsPath(runId, stepId), signal ? { query, signal } : { query });

type ToolOutputQuery = NonNullable<
  Paths['/api/runs/{id}/steps/{step_id}/tools/{invocation}/output']['get']['parameters']['query']
>;
export const downloadRunToolOutput = (
  runId: string,
  stepId: string,
  invocation: number,
  query: ToolOutputQuery,
  signal?: AbortSignal,
) => requestBlob(`${stepToolsPath(runId, stepId)}/${String(invocation)}/output`, query, signal);

export const downloadRunToolArtifact = (
  runId: string,
  stepId: string,
  invocation: number,
  ordinal: number,
  query: StepToolsQuery,
  signal?: AbortSignal,
) =>
  requestBlob(
    `${stepToolsPath(runId, stepId)}/${String(invocation)}/artifacts/${String(ordinal)}`,
    query,
    signal,
  );

export const cleanupRunToolResults = (runId: string, stepId: string, query: StepToolsQuery) =>
  request<undefined>(stepToolsPath(runId, stepId), {
    method: 'DELETE',
    query,
    body: {
      confirm_run_id: runId,
    } satisfies Paths['/api/runs/{id}/steps/{step_id}/tools']['delete']['requestBody']['content']['application/json'],
  });

/* --------------------------------- Отчёты --------------------------------- */

// URM-STUB(api): GET /api/reports/dead-accounts
export const reportDeadAccounts = (query: {
  filters?: string | undefined;
  days?: number | undefined;
  never_logged_in?: boolean | undefined;
  source_id?: string | undefined;
  limit?: number | undefined;
  offset?: number | undefined;
}) => request<Collection<DeadAccount>>('/reports/dead-accounts', { query });

// URM-STUB(api): GET /api/reports/access-grants
export const reportAccessGrants = async (query: {
  state?: 'approaching' | 'overdue' | 'expired_revoked' | undefined;
  source_id?: string | undefined;
  limit?: number | undefined;
  offset?: number | undefined;
}) =>
  validateIdentity(
    await request<Collection<AccessGrantReportItem>>('/reports/access-grants', { query }),
    z.object({ items: z.array(reportIdentity) }),
  );

/* ---------------------------------- Аудит --------------------------------- */

// URM-STUB(api): GET /api/audit/events
export const listAuditEvents = (query: {
  person_id?: string | undefined;
  filters?: string | undefined;
  action?: string | undefined;
  actor?: string | undefined;
  limit?: number | undefined;
  offset?: number | undefined;
}) => request<Collection<AuditEvent>>('/audit/events', { query });

// URM-STUB(api): GET /api/audit/export — файл.
export const exportAudit = (query: {
  format: 'json' | 'csv';
  action?: string | undefined;
  actor?: string | undefined;
  filters?: string | undefined;
}) => requestBlob('/audit/export', query);

/* -------------------------------- Настройки ------------------------------- */

export const groupRoleMappingsSchema = z
  .array(
    z.object({
      group_name: z
        .string()
        .trim()
        .min(1, 'valGroupRequired' satisfies MessageKey)
        .max(255, 'valMax255' satisfies MessageKey)
        // `=` разделяет цель аудита, поэтому сервер его отвергает:
        // проверяем на месте, чтобы пользователь не читал ответ сервера.
        .refine((name) => !name.includes('='), 'valGroupEquals' satisfies MessageKey),
      role: z.string().min(1, 'valRoleRequired' satisfies MessageKey),
    }),
  )
  .min(1, 'valMappingsRequired' satisfies MessageKey)
  .superRefine((mappings, context) => {
    const names = new Set<string>();
    mappings.forEach((mapping, index) => {
      const name = mapping.group_name.toLowerCase();
      if (names.has(name))
        context.addIssue({
          code: 'custom',
          path: [index, 'group_name'],
          message: 'valGroupDuplicate' satisfies MessageKey,
        });
      names.add(name);
    });
    // Сервер проверяет settings.manage у роли, а не её имя.
  });

async function listAll<T>(path: string, query: Record<string, unknown> = {}): Promise<T[]> {
  const items: T[] = [];
  for (let offset = 0; offset <= 10_000;) {
    const page = await request<Page<T>>(path, { query: { ...query, limit: 100, offset } });
    items.push(...page.items);
    if (items.length >= page.total) return items;
    if (page.items.length === 0)
      throw new Error('Список изменился во время загрузки. Повторите запрос.');
    offset += page.items.length;
  }
  throw new Error('Список превышает предел загрузки. Нужен постраничный просмотр.');
}

// URM-STUB(api): GET /api/settings/group-role-mappings
export const getGroupRoleMappings = () =>
  request<GroupRoleMapping[]>('/settings/group-role-mappings');

// URM-STUB(api): PUT /api/settings/group-role-mappings — заменяет всё; 409, если
// после изменения не останется администратора.
export const putGroupRoleMappings = (mappings: GroupRoleMapping[]) =>
  request<GroupRoleMapping[]>('/settings/group-role-mappings', {
    method: 'PUT',
    body: groupRoleMappingsSchema.parse(mappings),
  });

// URM-STUB(api): GET /api/settings/roles
export const listRoles = () => request<RoleDefinition[]>('/settings/roles');

// URM-STUB(api): POST /api/settings/roles
export const createRole = (body: { name: string; permissions: string[] }) =>
  request<RoleDefinition>('/settings/roles', { method: 'POST', body });

// URM-STUB(api): PUT /api/settings/roles/{name}
export const updateRole = (name: string, permissions: string[]) =>
  request<RoleDefinition>(`/settings/roles/${encodeURIComponent(name)}`, {
    method: 'PUT',
    body: { permissions },
  });

// URM-STUB(api): DELETE /api/settings/roles/{name}
export const deleteRole = (name: string) =>
  request<null>(`/settings/roles/${encodeURIComponent(name)}`, { method: 'DELETE' });

/* -------------------------------- Служебное ------------------------------- */

// URM-STUB(api): GET /version — вне префикса /api.
export const getVersion = async (): Promise<VersionInfo> => {
  const response = await fetch('/version', {
    headers: { Accept: 'application/json', ...traceHeaders() },
  });
  if (!response.ok) throw new Error(await response.text());
  return (await response.json()) as VersionInfo;
};
