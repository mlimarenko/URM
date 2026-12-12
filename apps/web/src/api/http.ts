// Единственное место, где приложение ходит в сеть.
// Пути и методы — ровно из раздела «API» ТЗ. Компоненты не знают о моках.
import type { ValidationError } from './types';
import { MOCKS_ENABLED } from '@/lib/mock-flag';
import { documentLanguage, translate, type MessageKey } from '@/i18n/messages';
import { graphDiagnosticLabel } from '@/lib/vocabulary';
import { isResourceErrorCode, type ResourceErrorCode } from './resource-types';
import { responseTraceId, traceHeaders } from './trace';
import { reportApiFailure } from '@/telemetry/api-failure';

const API_PREFIX = '/api';

/** Ошибки 400/401/403/404/409/500 приходят текстом. */
export class ApiError extends Error {
  status: number;
  code: ResourceErrorCode | undefined;
  /** trace id серверного span: по нему ищут запрос в Tempo и логах. */
  traceId: string | undefined;
  constructor(status: number, message: string, code?: ResourceErrorCode, traceId?: string) {
    super(message);
    this.status = status;
    this.name = 'ApiError';
    this.code = code;
    this.traceId = traceId;
  }
}

/** 422 при валидации графа или формы — JSON с нарушениями. */
export class ApiValidationError extends ApiError {
  violations: ValidationError['violations'];
  /** Нарушения, разложенные по имени поля из JSON Pointer — для форм. */
  fieldErrors: Record<string, string>;
  constructor(payload: ValidationError, status = 422, traceId?: string) {
    super(status, serverErrorMessage(status), undefined, traceId);
    this.name = 'ApiValidationError';
    this.violations = payload.violations;
    this.fieldErrors = {};
    for (const violation of payload.violations) {
      const field = violation.path.split('/').findLast(Boolean);
      if (field && !Object.hasOwn(this.fieldErrors, field))
        this.fieldErrors[field] = graphDiagnosticLabel(violation.code, documentLanguage());
    }
  }
}

function serverErrorMessage(status: number): string {
  const keys: Record<number, MessageKey> = {
    400: 'apiRequestInvalid',
    401: 'apiSignInRequired',
    403: 'apiAccessDenied',
    404: 'apiObjectMissing',
    409: 'apiConflict',
    422: 'apiValidationFailed',
    429: 'apiRateLimited',
  };
  return translate(
    status >= 500 ? 'apiServerFailed' : (keys[status] ?? 'apiRequestFailed'),
    documentLanguage(),
  );
}

function rejectServerFailure(response: Response, traceId?: string): void {
  if (response.status >= 500) {
    throw new ApiError(response.status, serverErrorMessage(response.status), undefined, traceId);
  }
}

function buildQuery(query?: Record<string, unknown>): string {
  if (!query) return '';
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value === undefined || value === null || value === '') continue;
    if (
      typeof value !== 'string' &&
      typeof value !== 'boolean' &&
      !(typeof value === 'number' && Number.isFinite(value))
    ) {
      throw new TypeError(`Unsupported query field: ${key}`);
    }
    params.set(key, String(value));
  }
  const qs = params.toString();
  return qs ? `?${qs}` : '';
}

interface RequestOptions {
  method?: string;
  query?: Record<string, unknown>;
  body?: unknown;
  signal?: AbortSignal;
}

/** URM-STUB(dev): заголовки-переключатели роли и сценария читает только мок. */
function devHeaders(): Record<string, string> {
  if (!MOCKS_ENABLED || typeof window === 'undefined') return {};
  const role = window.localStorage.getItem('urm.dev.role');
  const scenario = window.localStorage.getItem('urm.dev.scenario');
  const headers: Record<string, string> = {};
  if (role) headers['x-urm-dev-role'] = role;
  if (scenario) headers['x-urm-dev-scenario'] = scenario;
  return headers;
}

export function apiUrl(path: string, query?: Record<string, unknown>): string {
  return `${API_PREFIX}${path}${buildQuery(query)}`;
}

function isViolation(value: unknown): value is ValidationError['violations'][number] {
  return (
    value !== null &&
    typeof value === 'object' &&
    'code' in value &&
    typeof value.code === 'string' &&
    'path' in value &&
    typeof value.path === 'string' &&
    'message' in value &&
    typeof value.message === 'string'
  );
}

async function rejectFailure(response: Response, traceId?: string): Promise<never> {
  const text = await response.text();
  if (response.headers.get('content-type')?.includes('application/json')) {
    let payload: Partial<ValidationError> | null = null;
    try {
      const parsed: unknown = JSON.parse(text);
      if (
        parsed &&
        typeof parsed === 'object' &&
        'code' in parsed &&
        isResourceErrorCode(parsed.code)
      ) {
        throw new ApiError(
          response.status,
          serverErrorMessage(response.status),
          parsed.code,
          traceId,
        );
      }
      if (parsed && typeof parsed === 'object') payload = parsed;
    } catch (error) {
      if (error instanceof ApiError) throw error;
      // A malformed failure body is still a server refusal, not UI copy.
    }
    if (
      Array.isArray(payload?.violations) &&
      typeof payload.message === 'string' &&
      payload.violations.every(isViolation)
    ) {
      const error = new ApiValidationError(
        {
          violations: payload.violations,
          message: payload.message,
        },
        response.status,
        traceId,
      );
      throw error;
    }
  }
  rejectServerFailure(response, traceId);
  throw new ApiError(response.status, serverErrorMessage(response.status), undefined, traceId);
}

export async function request<T>(path: string, options: RequestOptions = {}): Promise<T> {
  const { method = 'GET', query, body, signal } = options;
  try {
    const response = await fetch(apiUrl(path, query), {
      method,
      credentials: 'same-origin',
      headers: {
        Accept: 'application/json',
        ...(body !== undefined ? { 'Content-Type': 'application/json' } : {}),
        ...devHeaders(),
        ...traceHeaders(),
      },
      ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
      ...(signal ? { signal } : {}),
    });
    const traceId = responseTraceId(response);
    if (!response.ok) await rejectFailure(response, traceId);

    if (response.status === 204) return undefined as T;

    const text = await response.text();
    if (!text) throw new ApiError(response.status, 'Empty API response');
    return JSON.parse(text) as T;
  } catch (error) {
    reportApiFailure(method, path, error);
    throw error;
  }
}

export async function requestBlob(
  path: string,
  query?: Record<string, unknown>,
  signal?: AbortSignal,
): Promise<Blob> {
  try {
    const response = await fetch(apiUrl(path, query), {
      credentials: 'same-origin',
      headers: { ...devHeaders(), ...traceHeaders() },
      ...(signal ? { signal } : {}),
    });
    const traceId = responseTraceId(response);
    if (!response.ok) {
      rejectServerFailure(response, traceId);
      throw new ApiError(response.status, serverErrorMessage(response.status), undefined, traceId);
    }
    return await response.blob();
  } catch (error) {
    reportApiFailure('GET', path, error);
    throw error;
  }
}

export async function streamResponse(url: string, signal: AbortSignal): Promise<Response> {
  try {
    const response = await fetch(url, {
      credentials: 'same-origin',
      signal,
      headers: { Accept: 'text/event-stream', ...devHeaders(), ...traceHeaders() },
    });
    const traceId = responseTraceId(response);
    if (!response.ok) {
      rejectServerFailure(response, traceId);
      throw new ApiError(response.status, serverErrorMessage(response.status), undefined, traceId);
    }
    return response;
  } catch (error) {
    reportApiFailure('GET', url, error);
    throw error;
  }
}
