// URM-STUB(dev): ждём запуск service worker моков, чтобы первые запросы не ушли
// в пустоту. Удаляется вместе с моками.
import { useEffect, useState, type ReactNode } from 'react';
import { MOCKS_ENABLED } from '@/lib/mock-flag';
// Outside I18nProvider (see __root.tsx): use translate, not the hook.
import { documentLanguage, translate } from '@/i18n/messages';

export function MockGate({ children }: Readonly<{ children: ReactNode }>) {
  const [ready, setReady] = useState(!MOCKS_ENABLED);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    if (!import.meta.env.DEV || !MOCKS_ENABLED) return;
    let cancelled = false;
    import('@/mocks/browser')
      .then(({ startMocks }) => startMocks())
      .then(() => {
        if (!cancelled) setReady(true);
      })
      .catch(() => {
        if (!cancelled) setFailed(true);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  if (failed) return <p role="alert">{translate('mockGateFailed', documentLanguage())}</p>;
  if (!ready) {
    return (
      <div className="flex min-h-screen items-center justify-center bg-background">
        <div className="flex items-center gap-3 text-sm text-muted-foreground">
          <span className="size-2 animate-pulse rounded-full bg-primary" />
          {translate('mockGatePreparing', documentLanguage())}
        </div>
      </div>
    );
  }

  return <>{children}</>;
}
