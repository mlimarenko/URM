import { afterEach, describe, expect, it, vi } from 'vitest';
import { request, requestBlob, streamResponse } from './http';

afterEach(() => vi.restoreAllMocks());
describe('public HTTP errors', () => {
  it('keeps the status-specific message for an empty-violations 400 response', async () => {
    vi.spyOn(globalThis, 'fetch').mockResolvedValue(
      new Response(JSON.stringify({ violations: [], message: 'private backend detail' }), {
        status: 400,
        headers: { 'Content-Type': 'application/json' },
      }),
    );
    await expect(request('/test')).rejects.toMatchObject({
      status: 400,
      message: 'Проверьте параметры запроса.',
    });
  });
  it.each([
    '{private backend detail',
    'null',
    '{"violations":[null],"message":"private backend detail"}',
  ])('sanitizes malformed JSON failure bodies', async (body) => {
    vi.spyOn(globalThis, 'fetch').mockResolvedValue(
      new Response(body, { status: 422, headers: { 'Content-Type': 'application/json' } }),
    );
    await expect(request('/test')).rejects.toHaveProperty(
      'message',
      'Проверьте обязательные поля и отмеченные ошибки.',
    );
  });
  it.each([400, 401, 403, 404, 409, 422, 429, 500])(
    'does not expose raw server details for HTTP %s',
    async (status) => {
      vi.spyOn(globalThis, 'fetch').mockImplementation(() =>
        Promise.resolve(new Response('private backend detail', { status })),
      );
      for (const call of [
        () => request('/test'),
        () => requestBlob('/test'),
        () => streamResponse('/test', new AbortController().signal),
      ]) {
        await expect(call()).rejects.not.toHaveProperty('message', 'private backend detail');
      }
    },
  );
});
