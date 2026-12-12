import { useState } from 'react';
import { Link } from '@tanstack/react-router';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Check } from 'lucide-react';
import { api, type NotificationItem } from '@/api';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { EmptyState, ErrorState, NoPermission, SkeletonRows } from '@/components/urm/states';
import { Pill } from '@/components/urm/primitives';
import { useSession } from '@/hooks/use-session';
import { useText } from '@/i18n/messages';
import { formatDateTime } from '@/lib/format';
import { NOTIFICATION_EVENTS } from './process-notification-model';

function NotificationCard({
  item,
  onRead,
}: Readonly<{ item: NotificationItem; onRead: () => void }>) {
  const t = useText();
  const { can } = useSession();
  const client = useQueryClient();
  const read = useMutation({
    mutationFn: () => api.markNotificationRead(item.id),
    onSuccess: () => {
      onRead();
      void client.invalidateQueries({ queryKey: ['notifications'] });
    },
  });
  const eventLabel =
    item.event in NOTIFICATION_EVENTS
      ? t(NOTIFICATION_EVENTS[item.event as keyof typeof NOTIFICATION_EVENTS])
      : t('notificationsTitle');
  return (
    <article
      data-slot="notification"
      className="flex min-w-0 flex-col gap-4 rounded-md border border-border bg-card p-4"
    >
      <header className="flex flex-wrap items-start justify-between gap-2">
        <h2 className="min-w-0 flex-1 break-words text-base font-semibold">{item.subject}</h2>
        <Pill tone={item.read_at ? 'neutral' : 'brand'}>
          {t(item.read_at ? 'notificationsRead' : 'notificationsUnread')}
        </Pill>
      </header>
      <p className="whitespace-pre-wrap break-words text-sm">{item.body}</p>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-xs text-muted-foreground">
        <span>{eventLabel}</span>
        <time dateTime={item.created_at}>{formatDateTime(item.created_at)}</time>
      </div>
      <footer className="flex flex-wrap items-center gap-2">
        {can('runs.read') ? (
          <Link
            to="/runs/$id"
            params={{ id: item.run_id }}
            className="text-sm text-primary hover:underline"
          >
            {t('notificationsOpenRun')}
          </Link>
        ) : null}
        {!item.read_at ? (
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={read.isPending}
            onClick={() => {
              read.mutate();
            }}
          >
            <Check className="size-4" aria-hidden="true" />
            {t('notificationsMarkRead')}
          </Button>
        ) : null}
      </footer>
      {read.error ? (
        <p role="alert" className="text-sm text-danger">
          {t('notificationsReadFailed')}
        </p>
      ) : null}
    </article>
  );
}

export function NotificationInbox() {
  const t = useText();
  const { can } = useSession();
  const [unreadOnly, setUnreadOnly] = useState(false);
  const [offset, setOffset] = useState(0);
  const query = useQuery({
    queryKey: ['notifications', { unread_only: unreadOnly, limit: 20, offset }],
    queryFn: () => api.listNotifications({ unread_only: unreadOnly, limit: 20, offset }),
    enabled: can('notifications.read'),
  });
  if (!can('notifications.read')) return <NoPermission permission="notifications.read" />;
  return (
    <div className="flex min-w-0 flex-col gap-4">
      <div className="flex flex-wrap items-center gap-2">
        <Checkbox
          id="notifications-unread"
          checked={unreadOnly}
          onCheckedChange={(checked) => {
            setUnreadOnly(checked === true);
            setOffset(0);
          }}
        />
        <label className="text-sm font-medium" htmlFor="notifications-unread">
          {t('notificationsUnreadOnly')}
        </label>
        {query.data && !query.error ? (
          <output className="ml-auto text-xs text-muted-foreground" aria-live="polite">
            {t('notificationsUnreadCount', { count: query.data.unread_count })}
          </output>
        ) : null}
      </div>
      {query.isPending ? <SkeletonRows rows={3} /> : null}
      {query.error ? <ErrorState error={query.error} onRetry={query.refetch} /> : null}
      {query.data && !query.error ? (
        <>
          {query.data.items.length ? (
            query.data.items.map((item) => (
              <NotificationCard
                key={item.id}
                item={item}
                onRead={() => {
                  if (unreadOnly && query.data.items.length === 1 && offset > 0)
                    setOffset((previous) => Math.max(0, previous - 20));
                }}
              />
            ))
          ) : (
            <EmptyState title={t(unreadOnly ? 'notificationsUnreadEmpty' : 'notificationsEmpty')} />
          )}
          {query.data.total > 20 || offset > 0 ? (
            <nav className="flex justify-end gap-2" aria-label={t('notificationsTitle')}>
              <Button
                type="button"
                variant="outline"
                disabled={offset === 0 || query.isFetching}
                onClick={() => {
                  setOffset((previous) => Math.max(0, previous - 20));
                }}
              >
                {t('previous')}
              </Button>
              <Button
                type="button"
                variant="outline"
                disabled={offset + 20 >= query.data.total || query.isFetching}
                onClick={() => {
                  setOffset((previous) => previous + 20);
                }}
              >
                {t('next')}
              </Button>
            </nav>
          ) : null}
        </>
      ) : null}
    </div>
  );
}
