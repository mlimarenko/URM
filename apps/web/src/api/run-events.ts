import { apiUrl, ApiError, streamResponse } from './http';
import type { RunSummary, RunStep } from './types';

type EndReason = 'finished' | 'bound' | 'error';
interface Events {
  run: (run: RunSummary) => void;
  step: (step: RunStep) => void;
  status: (status: 'connecting' | 'open' | 'closed') => void;
  error: (error: ApiError) => void;
}

function frame(text: string, events: Events): EndReason | null {
  let name = '';
  const lines: string[] = [];
  for (const line of text.split('\n')) {
    if (line.startsWith('event:')) name = line.slice(6).trim();
    if (line.startsWith('data:')) lines.push(line.slice(5).trimStart());
  }
  if (lines.length === 0 || !['run', 'step', 'end'].includes(name)) return null;
  const payload: unknown = JSON.parse(lines.join('\n'));
  if (name === 'run') events.run(payload as RunSummary);
  if (name === 'step') events.step(payload as RunStep);
  if (name === 'end') {
    const reason = (payload as { reason?: unknown }).reason;
    return reason === 'finished' || reason === 'bound' ? reason : 'error';
  }
  return null;
}

async function consume(body: ReadableStream<Uint8Array>, events: Events): Promise<EndReason> {
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return 'error';
      buffer += decoder.decode(value, { stream: true });
      buffer = buffer.replaceAll('\r\n', '\n');
      let boundary: number;
      while ((boundary = buffer.indexOf('\n\n')) >= 0) {
        const reason = frame(buffer.slice(0, boundary), events);
        buffer = buffer.slice(boundary + 2);
        if (reason !== null) return reason;
      }
      if (buffer.length > 1_048_576) throw new Error('SSE frame exceeds limit');
    }
  } finally {
    await reader.cancel().catch(() => undefined);
    reader.releaseLock();
  }
}

/** Уход со страницы закрывает поток и запланированное переподключение. */
export function subscribeRunEvents(id: string, events: Events): () => void {
  const controller = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let retry = 500;
  const reconnect = () => {
    events.status('connecting');
    timer = setTimeout(() => {
      void connect();
    }, retry);
    retry = Math.min(retry * 2, 8000);
  };
  const connect = async () => {
    try {
      const response = await streamResponse(
        apiUrl(`/runs/${encodeURIComponent(id)}/events`),
        controller.signal,
      );
      if (!response.body) throw new Error('SSE body is missing');
      events.status('open');
      const reason = await consume(response.body, events);
      if (controller.signal.aborted) return;
      if (reason === 'finished') events.status('closed');
      else reconnect();
    } catch (error) {
      if (controller.signal.aborted) return;
      if (error instanceof ApiError && [401, 403, 404].includes(error.status)) {
        events.status('closed');
        events.error(error);
      } else reconnect();
    }
  };
  void connect();
  return () => {
    controller.abort();
    clearTimeout(timer);
  };
}
