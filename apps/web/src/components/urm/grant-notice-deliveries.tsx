import { useInfiniteQuery } from '@tanstack/react-query';
import { memo, useMemo } from 'react';
import { api, ApiError, type AccessGrant, type GrantNoticeDeliveryPage } from '@/api';
import { Button } from '@/components/ui/button';
import { useText, type MessageKey } from '@/i18n/messages';
import { useLanguage } from '@/i18n/context';
import { formatDateTime } from '@/lib/format';
import { Pill, type Tone } from './primitives';
import { ErrorState, SkeletonRows } from './states';

type Delivery = GrantNoticeDeliveryPage['items'][number];
type DeliveryState = Delivery['state'];
const STATES = {
  pending: { label: 'grantNoticePending', tone: 'neutral' },
  sending: { label: 'grantNoticeSending', tone: 'neutral' },
  sent: { label: 'grantNoticeSent', tone: 'ok' },
  failed: { label: 'grantNoticeFailed', tone: 'danger' },
  uncertain: { label: 'grantNoticeUncertain', tone: 'warn' },
  invalidated: { label: 'grantNoticeInvalidated', tone: 'neutral' },
} as const satisfies Record<DeliveryState, { label: MessageKey; tone: Tone }>;

export function GrantNoticeDeliveries({ grant }: Readonly<{ grant: AccessGrant }>) {
  const t = useText();
  const query = useInfiniteQuery({
    queryKey: ['grant-notices', grant.person_id, grant.id],
    initialPageParam: '',
    queryFn: ({ pageParam }) => api.listGrantNotices(grant.person_id, grant.id, pageParam),
    getNextPageParam: (page) => (page.items.length === 2000 ? page.items.at(-1)?.id : undefined),
    retry: false,
    refetchInterval: 30_000,
  });
  const items = useMemo(() => query.data?.pages.flatMap((page) => page.items) ?? [], [query.data]);
  const accessDenied =
    query.error instanceof ApiError && (query.error.status === 401 || query.error.status === 403);
  const keepPreviousPage = query.isFetchNextPageError && !accessDenied;
  const showData = Boolean(query.data) && (!query.error || keepPreviousPage);
  let content = <SkeletonRows rows={2} />;
  if (!query.isPending) {
    content = showData ? (
      <GrantNoticeOutcomes grant={grant} items={items} />
    ) : (
      <ErrorState error={query.error} onRetry={query.refetch} compact />
    );
  }
  return (
    <div className="flex min-w-0 flex-col gap-2">
      <h5 className="text-sm font-medium">{t('grantNoticeDeliveryTitle')}</h5>
      {content}
      {keepPreviousPage ? (
        <ErrorState error={query.error} onRetry={() => query.fetchNextPage()} compact />
      ) : null}
      {showData && query.hasNextPage ? (
        <Button
          type="button"
          variant="outline"
          className="self-start"
          disabled={query.isFetchingNextPage}
          onClick={() => {
            void query.fetchNextPage();
          }}
        >
          {t('grantNoticeMoreOutcomes')}
        </Button>
      ) : null}
    </div>
  );
}

const GrantNoticeOutcomes = memo(function GrantNoticeOutcomes({
  grant,
  items,
}: Readonly<{ grant: AccessGrant; items: GrantNoticeDeliveryPage['items'] }>) {
  const t = useText();
  const { language } = useLanguage();
  // A notice stage commonly stamps many recipients with the same delivery time.
  // Share display values within this page set, not across users or languages.
  const formattedDates = useMemo(() => {
    const dates = new Map<string, string>();
    for (const item of items) {
      const timestamp = item.sent_at;
      if (timestamp && !dates.has(timestamp)) {
        dates.set(timestamp, formatDateTime(timestamp, language));
      }
    }
    return dates;
  }, [items, language]);
  return items.length ? (
    <ul className="flex min-w-0 flex-col gap-2">
      {items.map((item) => (
        <GrantNoticeOutcome
          key={item.id}
          item={item}
          formattedDate={formattedDates.get(item.sent_at ?? '')}
          stageIndex={
            item.current
              ? (grant.notice_policy?.stages.findIndex((stage) => stage.id === item.stage_id) ?? -1)
              : -1
          }
        />
      ))}
    </ul>
  ) : (
    <p className="text-muted-foreground">{t('grantNoticeNoDelivery')}</p>
  );
});

const GrantNoticeOutcome = memo(function GrantNoticeOutcome({
  item,
  stageIndex,
  formattedDate,
}: Readonly<{ item: Delivery; stageIndex: number; formattedDate: string | undefined }>) {
  const t = useText();
  const status = STATES[item.state];
  const windowLabel = t(item.current ? 'grantNoticeCurrentWindow' : 'grantNoticePreviousWindow');
  const stageLabel =
    stageIndex >= 0 ? t('grantNoticeStage', { count: stageIndex + 1 }) : windowLabel;
  return (
    <li className="flex min-w-0 flex-col gap-1 rounded-md border border-border p-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="break-all">{item.mail_to ?? t('grantNoticeUnknownAddress')}</span>
        <Pill tone={status.tone}>{t(status.label)}</Pill>
      </div>
      <span className="text-muted-foreground">{stageLabel}</span>
      {item.sent_at ? (
        <time className="text-muted-foreground" dateTime={item.sent_at}>
          {formattedDate}
        </time>
      ) : null}
      {item.state === 'uncertain' ? (
        <p className="text-muted-foreground">{t('grantNoticeUnverifiedHint')}</p>
      ) : null}
    </li>
  );
});
