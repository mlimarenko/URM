import { createFileRoute } from '@tanstack/react-router';
import { AppShell } from '@/components/urm/app-shell';
import { NotificationInbox } from '@/components/notifications/notification-inbox';
import { useText, translate, documentLanguage } from '@/i18n/messages';

export const Route = createFileRoute('/notifications')({
  head: () => ({
    meta: [{ title: translate('notificationsTitle', documentLanguage()) + ' — URM Console' }],
  }),
  component: NotificationsPage,
});

function NotificationsPage() {
  const t = useText();
  return (
    <AppShell title={t('notificationsTitle')} subtitle={t('notificationsDescription')}>
      <NotificationInbox />
    </AppShell>
  );
}
