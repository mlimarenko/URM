import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { useText } from '@/i18n/messages';
import { retryConsent, useConsentState, writeConsent } from '@/telemetry/consent';
import { InlineError } from './states';

/**
 * Personal telemetry choice. It belongs to the authenticated principal, so the
 * account preference is authoritative; signed-out visitors get the same toggle
 * over their browser-local choice.
 */
export function TelemetrySettings() {
  const state = useConsentState();
  const t = useText();
  const checked = state.consent === 'granted';
  const failed = state.status === 'error';
  const busy = state.pending || state.status === 'loading';

  return (
    <section aria-labelledby="telemetry-settings-heading" className="flex flex-col gap-3">
      <div className="flex flex-col gap-1">
        <h2 id="telemetry-settings-heading" className="text-sm font-semibold text-foreground">
          {t('telemetrySettingsTitle')}
        </h2>
        <p className="text-sm text-muted-foreground">{t('telemetrySettingsBody')}</p>
      </div>

      {state.status === 'loading' ? (
        <p className="text-sm text-muted-foreground">{t('telemetrySettingsLoading')}</p>
      ) : (
        <div className="flex items-center gap-2">
          <Checkbox
            id="telemetry-consent"
            checked={checked}
            disabled={busy || failed}
            onCheckedChange={(value) => {
              void writeConsent(value === true ? 'granted' : 'denied');
            }}
          />
          <label htmlFor="telemetry-consent" className="text-sm text-foreground">
            {t('telemetrySettingsToggle')}
          </label>
        </div>
      )}

      {failed ? (
        <div className="flex flex-wrap items-center gap-2">
          <InlineError announce>
            {state.failure === 'save'
              ? t('telemetrySettingsSaveFailed')
              : t('telemetrySettingsError')}
          </InlineError>
          <Button type="button" variant="outline" size="sm" onClick={retryConsent}>
            {t('telemetrySettingsRetry')}
          </Button>
        </div>
      ) : null}

      <p className="text-xs text-muted-foreground">
        {state.scope === 'account'
          ? t('telemetrySettingsAccountScope')
          : t('telemetrySettingsBrowserScope')}
      </p>
    </section>
  );
}
