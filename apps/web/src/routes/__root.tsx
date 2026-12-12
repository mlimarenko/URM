import { Button } from '@/components/ui/button';
import { type QueryClient, QueryClientProvider } from '@tanstack/react-query';
import {
  Outlet,
  Link,
  createRootRouteWithContext,
  useRouter,
  HeadContent,
} from '@tanstack/react-router';
import { SessionProvider } from '@/hooks/session-provider';
import { ThemeProvider } from '@/theme/ThemeProvider';
import { I18nProvider } from '@/i18n/I18nProvider';
import { MockGate } from '@/components/urm/mock-gate';
import { Toaster } from '@/components/ui/sonner';
import { SessionGate } from '@/components/urm/session-gate';
import { ConsentPrompt } from '@/components/urm/consent-prompt';
import { BrandingSync } from '@/components/urm/branding';
import { translate, documentLanguage } from '@/i18n/messages';
import { useLanguage } from '@/i18n/context';
import { useEffect, useRef } from 'react';

function NotFoundComponent() {
  const t = (key: Parameters<typeof translate>[0]) => translate(key, documentLanguage());
  return (
    <div className="flex min-h-screen items-center justify-center bg-background px-4">
      <div className="max-w-md rounded-lg border bg-card p-6 text-center">
        <h1 className="font-mono text-6xl font-bold text-foreground">404</h1>
        <h2 className="mt-4 text-lg font-semibold text-foreground">{t('notFoundTitle')}</h2>
        <p className="mt-2 text-sm text-muted-foreground">{t('notFoundHint')}</p>
        <Link
          to="/"
          className="mt-6 inline-flex items-center justify-center rounded-md bg-primary px-4 py-2 text-sm font-semibold text-primary-foreground"
        >
          {t('toRiskOverview')}
        </Link>
      </div>
    </div>
  );
}

function ErrorComponent({ reset }: Readonly<{ reset: () => void }>) {
  const router = useRouter();
  // A root failure replaces RootComponent, including its I18nProvider.
  const t = (key: Parameters<typeof translate>[0]) => translate(key, documentLanguage());

  return (
    <div className="flex min-h-screen items-center justify-center bg-background px-4">
      <div className="max-w-lg rounded-lg border bg-card p-6 text-center">
        <h1 className="text-lg font-semibold tracking-tight text-foreground">{t('errorTitle')}</h1>
        <p className="mt-2 text-sm text-muted-foreground">{t('errorHint')}</p>
        <div className="mt-6 flex flex-wrap justify-center gap-2">
          <Button
            variant="default"
            size="default"
            onClick={() => {
              void router.invalidate();
              reset();
            }}
          >
            {t('retry')}
          </Button>
          <a
            href="/"
            className="rounded-md border border-border bg-muted/50 px-4 py-2 text-sm font-medium text-foreground"
          >
            {t('toOverview')}
          </a>
        </div>
      </div>
    </div>
  );
}

export const Route = createRootRouteWithContext<{ queryClient: QueryClient }>()({
  head: () => ({
    meta: [
      { charSet: 'utf-8' },
      { name: 'viewport', content: 'width=device-width, initial-scale=1' },
      { title: translate('metaRootTitle', documentLanguage()) },
      {
        name: 'description',
        content: translate('metaRootDescription', documentLanguage()),
      },
      { property: 'og:title', content: translate('metaRootTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaRootOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary_large_image' },
    ],
  }),
  component: RootComponent,
  notFoundComponent: NotFoundComponent,
  errorComponent: ErrorComponent,
});

/** Заголовок и meta маршрута зависят от языка: при смене языка пересчитываем head. */
function HeadLanguageSync() {
  const { language } = useLanguage();
  const router = useRouter();
  const first = useRef(true);
  useEffect(() => {
    if (first.current) {
      first.current = false;
      return;
    }
    void router.invalidate();
  }, [language, router]);
  return null;
}

function RootComponent() {
  const { queryClient } = Route.useRouteContext();

  return (
    <QueryClientProvider client={queryClient}>
      <HeadContent />
      <MockGate>
        <I18nProvider>
          <HeadLanguageSync />
          <ThemeProvider>
            <BrandingSync />
            <SessionProvider>
              {/* Required: nested routes render here. Removing <Outlet /> breaks all child routes. */}
              <SessionGate>
                <Outlet />
              </SessionGate>
              <ConsentPrompt />
              <Toaster position="bottom-left" />
            </SessionProvider>
          </ThemeProvider>
        </I18nProvider>
      </MockGate>
    </QueryClientProvider>
  );
}
