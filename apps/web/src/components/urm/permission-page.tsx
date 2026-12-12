import type { ReactNode } from 'react';
import { AppShell } from './app-shell';
import { NoPermission } from './states';

export function PermissionPage({
  title,
  permission,
}: Readonly<{ title: ReactNode; permission: string }>) {
  return (
    <AppShell title={title}>
      <NoPermission permission={permission} />
    </AppShell>
  );
}
