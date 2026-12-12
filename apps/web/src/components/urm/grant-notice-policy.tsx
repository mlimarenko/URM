import type { GrantNoticePolicy } from '@/api';
import { useText } from '@/i18n/messages';
import { useLanguage } from '@/i18n/context';
import { noticeDuration } from './process-access-settings-model';

export function GrantNoticeSummary({
  policy,
  showUnconfigured = true,
}: Readonly<{ policy: GrantNoticePolicy; showUnconfigured?: boolean }>) {
  const t = useText();
  if (!policy.stages.length) return showUnconfigured ? <span>{t('accessNoticeNone')}</span> : null;
  return (
    <span className="break-words [overflow-wrap:anywhere]">
      {t('grantNoticeSummary', { count: policy.stages.length })}
    </span>
  );
}

export function GrantNoticePolicyDetails({ policy }: Readonly<{ policy: GrantNoticePolicy }>) {
  const t = useText();
  const { language } = useLanguage();
  if (!policy.stages.length) return null;
  return (
    <details className="min-w-0">
      <summary className="cursor-pointer text-sm font-medium">
        {t('grantNoticeConfiguration')}
      </summary>
      <ol className="flex min-w-0 flex-col gap-4 pt-2">
        {policy.stages.map((stage, index) => {
          const duration = noticeDuration(
            stage.timing.kind === 'before_expiry' ? stage.timing.offset_seconds : 0,
          );
          let recipients: string;
          if (stage.recipients.kind === 'addresses') {
            recipients = stage.recipients.addresses.join(', ');
          } else {
            recipients = t(
              stage.recipients.kind === 'holder' ? 'grantNoticeHolder' : 'grantNoticeManager',
            );
          }
          return (
            <li key={stage.id} className="flex min-w-0 flex-col gap-1 border-l border-border pl-2">
              <span className="font-medium">{t('grantNoticeStage', { count: index + 1 })}</span>
              <span>
                {stage.timing.kind === 'expired'
                  ? t('grantNoticeExpired')
                  : t('grantNoticeReadTiming', {
                      duration: new Intl.NumberFormat(language, {
                        style: 'unit',
                        unit: { days: 'day', hours: 'hour', minutes: 'minute', seconds: 'second' }[
                          duration.unit
                        ],
                        unitDisplay: 'short',
                      }).format(duration.amount),
                    })}
              </span>
              <span className="break-words [overflow-wrap:anywhere]">{recipients}</span>
              <dl className="min-w-0">
                <dt className="text-muted-foreground">{t('notificationSubject')}</dt>
                <dd className="break-words [overflow-wrap:anywhere]">{stage.subject}</dd>
                <dt className="text-muted-foreground">{t('notificationBody')}</dt>
                <dd className="whitespace-pre-wrap break-words [overflow-wrap:anywhere]">
                  {stage.body}
                </dd>
              </dl>
            </li>
          );
        })}
      </ol>
    </details>
  );
}
