import { Button } from '@/components/ui/button';
import type { ReactNode } from 'react';
import type { UseQueryResult } from '@tanstack/react-query';
import { AlertTriangle, Inbox, Lock, RefreshCw } from 'lucide-react';
import { ApiError } from '@/api';
import { cn } from '@/lib/utils';
import { useText } from '@/i18n/messages';

export function InlineError({
  children,
  id,
  announce,
  className,
}: Readonly<{ children: ReactNode; id?: string; announce?: boolean; className?: string }>) {
  return (
    <p
      id={id}
      role={announce ? 'alert' : undefined}
      className={cn('text-sm text-danger', className)}
    >
      {children}
    </p>
  );
}

export function EmptyState({
  title,
  hint,
  action,
}: Readonly<{
  title: string;
  hint?: string | undefined;
  action?: ReactNode | undefined;
}>) {
  return (
    <div className="flex flex-col items-center gap-2 px-4 py-8 text-center">
      <Inbox className="mb-2 size-5 text-muted-foreground" aria-hidden="true" />
      <p className="text-sm font-medium text-foreground">{title}</p>
      {hint ? <p className="max-w-sm text-xs text-muted-foreground">{hint}</p> : null}
      {action}
    </div>
  );
}

export function NoPermission({ permission }: Readonly<{ permission: string }>) {
  const t = useText();
  return (
    <div className="flex flex-col items-center gap-2 px-4 py-8 text-center">
      <Lock className="mb-2 size-5 text-muted-foreground" aria-hidden="true" />
      <p className="text-sm font-medium text-foreground">{t('noPermission')}</p>
      <p className="max-w-sm text-xs text-muted-foreground">
        {permission ? (
          <>
            {t('permissionRequired')}{' '}
            <span className="font-mono text-muted-foreground">{permission}</span>.{' '}
          </>
        ) : (
          `${t('noRolePermission')} `
        )}
        {t('permissionAssigned')}
      </p>
    </div>
  );
}

export function ErrorState({
  error,
  onRetry,
  compact = false,
}: Readonly<{
  error: unknown;
  onRetry?: () => unknown;
  compact?: boolean | undefined;
}>) {
  const t = useText();
  const status = error instanceof ApiError ? error.status : null;
  const traceId = error instanceof ApiError ? error.traceId : undefined;

  if (status === 403) {
    return <NoPermission permission="" />;
  }

  return (
    <div
      role="alert"
      className={cn(
        'flex flex-col items-center gap-3 text-center',
        compact ? 'px-4 py-4' : 'px-4 py-8',
      )}
    >
      <AlertTriangle className="size-5 text-danger" aria-hidden="true" />
      <p className="text-sm font-medium text-foreground">
        {t('loadFailed')}
        {status ? ` (HTTP ${String(status)})` : ''}
      </p>
      {traceId ? (
        <p className="max-w-full font-mono text-xs leading-4 break-all text-muted-foreground">
          {t('traceReference', { traceId })}
        </p>
      ) : null}
      {onRetry ? (
        <Button
          type="button"
          onClick={() => {
            void onRetry();
          }}
          variant="outline"
          size="sm"
        >
          <RefreshCw className="size-3.5" /> {t('retry')}
        </Button>
      ) : null}
    </div>
  );
}

export function SkeletonRows({
  rows = 6,
  className,
}: Readonly<{
  rows?: number | undefined;
  className?: string | undefined;
}>) {
  const t = useText();
  const rowKeys = Array.from({ length: rows }, (_, index) => `skeleton-row-${String(index)}`);
  return (
    <div className={cn('flex flex-col gap-2 p-4', className)} aria-busy="true" aria-live="polite">
      <span className="text-sm text-foreground">{t('loading')}</span>
      {rowKeys.map((key, index) => (
        <div
          key={key}
          className="h-9 animate-pulse rounded-md bg-muted/50"
          style={{ animationDelay: `${String(index * 70)}ms` }}
        />
      ))}
    </div>
  );
}

/** Keep loading, failed, and loaded content mutually exclusive for a resource. */
export function QueryBoundary<T>({
  query,
  rows = 6,
  children,
}: Readonly<{
  query: UseQueryResult<T>;
  rows?: number;
  children: (data: T) => ReactNode;
}>) {
  if (query.isPending) return <SkeletonRows rows={rows} />;
  if (query.error) return <ErrorState error={query.error} onRetry={query.refetch} />;
  return <>{children(query.data)}</>;
}
