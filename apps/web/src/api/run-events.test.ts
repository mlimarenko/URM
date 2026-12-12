import { afterEach, describe, expect, it, vi } from 'vitest';
import { subscribeRunEvents } from './run-events';

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function stream(text: string) {
  return new Response(
    new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new TextEncoder().encode(text));
        controller.close();
      },
    }),
    { headers: { 'content-type': 'text/event-stream' } },
  );
}

function handlers() {
  return { run: vi.fn(), step: vi.fn(), status: vi.fn(), error: vi.fn() };
}

describe('run SSE wire protocol', () => {
  it('consumes named run/step events and stops on finished', async () => {
    const fetch = vi
      .fn()
      .mockResolvedValue(
        stream(
          'event: open\ndata: {}\n\nevent: run\ndata: {"id":"r"}\n\nevent: step\ndata: {"name":"s"}\n\nevent: end\ndata: {"reason":"finished"}\n\n',
        ),
      );
    vi.stubGlobal('fetch', fetch);
    const events = handlers();
    const close = subscribeRunEvents('r', events);
    await vi.waitFor(() => {
      expect(events.status).toHaveBeenCalledWith('closed');
    });
    expect(events.run).toHaveBeenCalledWith({ id: 'r' });
    expect(events.step).toHaveBeenCalledWith({ name: 's' });
    expect(fetch).toHaveBeenCalledOnce();
    close();
  });
  it.each([401, 403, 404])('does not retry HTTP %s', async (status) => {
    const fetch = vi.fn().mockResolvedValue(new Response('not allowed', { status }));
    vi.stubGlobal('fetch', fetch);
    const events = handlers();
    const close = subscribeRunEvents('r', events);
    await vi.waitFor(() => {
      expect(events.error).toHaveBeenCalled();
    });
    expect(fetch).toHaveBeenCalledOnce();
    close();
  });
  it('reconnects after bound and stops on unmount', async () => {
    vi.useFakeTimers();
    const fetch = vi
      .fn()
      .mockImplementation(() =>
        Promise.resolve(stream('event: end\ndata: {"reason":"bound"}\n\n')),
      );
    vi.stubGlobal('fetch', fetch);
    const events = handlers();
    const close = subscribeRunEvents('r', events);
    await vi.advanceTimersByTimeAsync(500);
    expect(fetch).toHaveBeenCalledTimes(2);
    close();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(fetch).toHaveBeenCalledTimes(2);
  });
});
