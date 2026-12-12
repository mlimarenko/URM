import { Button } from '@/components/ui/button';
import { useText } from '@/i18n/messages';
import { retryConsent, useConsentState, writeConsent } from '@/telemetry/consent';

/**
 * Consent gate for product analytics. It stays hidden while the choice is
 * loading and after a decision; the telemetry client itself refuses to send
 * anything before `granted`. The prompt never dismisses into a silent grant.
 */
export function ConsentPrompt() {
  const state = useConsentState();
  const t = useText();
  const failed = state.status === 'error';
  const needsDecision = state.status === 'ready' && state.consent === 'unknown';
  if (!failed && !needsDecision) return null;
  return (
    <section
      aria-label={t('telemetryConsentTitle')}
      className="fixed inset-x-0 bottom-0 z-50 grid max-h-dvh grid-rows-[minmax(0,1fr)] overflow-y-auto border-t bg-card/95 px-4 py-3 shadow-lg backdrop-blur"
    >
      <div className="mx-auto grid min-h-0 w-full max-w-3xl grid-rows-[minmax(0,1fr)_auto] gap-3 md:grid-cols-[minmax(0,1fr)_auto] md:grid-rows-[minmax(0,1fr)] md:items-center">
        <div className="min-w-0 overflow-y-auto [overflow-wrap:anywhere]">
          <h2 className="text-sm font-semibold text-foreground">{t('telemetryConsentTitle')}</h2>
          <p className="mt-1 text-xs text-muted-foreground">{t('telemetryConsentBody')}</p>
          {failed ? (
            <p role="alert" className="mt-1 text-xs text-danger">
              {t('telemetryConsentError')}
            </p>
          ) : null}
        </div>
        <div className="flex max-w-full flex-wrap gap-2">
          {failed ? (
            <Button variant="outline" size="sm" onClick={retryConsent}>
              {t('telemetryConsentRetry')}
            </Button>
          ) : null}
          <Button
            variant="outline"
            size="sm"
            disabled={state.pending || failed}
            onClick={() => {
              void writeConsent('denied');
            }}
          >
            {t('telemetryConsentDecline')}
          </Button>
          <Button
            size="sm"
            disabled={state.pending || failed}
            onClick={() => {
              void writeConsent('granted');
            }}
          >
            {t('telemetryConsentAccept')}
          </Button>
        </div>
      </div>
    </section>
  );
}
