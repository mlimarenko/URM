// URM-STUB(dev): включение моков одним флагом. Удаляется при подключении API.
import { setupWorker } from 'msw/browser';
import { HttpNetworkFrame } from 'msw/experimental';
import { handlers } from './handlers';

const worker = setupWorker(...handlers);

let started: Promise<unknown> | null = null;

export function startMocks() {
  if (started) return started;
  started = worker.start({
    onUnhandledFrame({ frame, defaults }) {
      if (!(frame instanceof HttpNetworkFrame)) return;
      const path = new URL(frame.data.request.url).pathname;
      if (path.startsWith('/api/') || path === '/version') defaults.error();
    },
    quiet: true,
    serviceWorker: { url: '/mockServiceWorker.js' },
  });
  return started;
}
