import { useState } from 'react';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { api, ApiError, type RunSummary } from '@/api';
import { Button } from '@/components/ui/button';
import { useSession } from '@/hooks/use-session';
import { useText, type MessageKey } from '@/i18n/messages';
import { ConfirmDangerous } from './confirm-dangerous';

const UNAVAILABLE: Record<
  NonNullable<RunSummary['payload_cleanup_unavailable_reason']>,
  MessageKey
> = {
  running: 'runDataCleanupRunning',
  identity_unavailable: 'runDataCleanupIdentityUnknown',
  lifecycle_pending: 'runDataCleanupLifecyclePending',
  resource_operation_retained: 'runDataCleanupResourceRetained',
};

function cleanupErrorMessage(error: unknown): MessageKey {
  if (error instanceof ApiError) {
    if ([401, 403].includes(error.status)) return 'apiAccessDenied';
    if (error.status === 409) return 'runDataCleanupBlocked';
  }
  return 'runDataCleanupError';
}

export function RunDataCleanup({
  run,
  cleaned,
  onCleaned,
}: Readonly<{ run: RunSummary; cleaned: boolean; onCleaned: () => void }>) {
  const t = useText();
  const { can } = useSession();
  const queryClient = useQueryClient();
  const [open, setOpen] = useState(false);
  const allowed = can('runs.read') && can('runs.data.cleanup');
  const eligible = allowed && run.payload_cleanup_available && !cleaned;
  if (open && !eligible) setOpen(false);
  const cleanup = useMutation({
    mutationFn: () => api.cleanupRunData(run.id),
    onSuccess: async () => {
      setOpen(false);
      onCleaned();
      const payloadKeys = [
        ['run-graph', run.id],
        ['run-step-logs', run.id],
        ['run-step-tools', run.id],
      ];
      await Promise.all(
        [['runs'], ...payloadKeys].map((queryKey) => queryClient.cancelQueries({ queryKey })),
      );
      for (const queryKey of payloadKeys) queryClient.removeQueries({ queryKey });
      // Do not retain old step payloads in detail cache if the confirming GET
      // fails or this view unmounts before it completes.
      await queryClient.resetQueries({ queryKey: ['runs'] });
    },
    onError: async () => {
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['runs', run.id] }),
        queryClient.invalidateQueries({ queryKey: ['auth', 'me'] }),
      ]);
    },
  });
  if (!allowed || cleaned) return null;
  const reason = run.payload_cleanup_unavailable_reason;
  const error = cleanup.isError ? (
    <p role="alert" className="max-w-72 text-xs text-danger">
      {t(cleanupErrorMessage(cleanup.error))}
    </p>
  ) : undefined;
  return (
    <div className="flex min-w-0 flex-col gap-2" data-slot="run-data-cleanup">
      <Button
        variant="outline"
        size="sm"
        className="h-auto min-h-8 whitespace-normal text-danger"
        disabled={!eligible || cleanup.isPending}
        aria-describedby={reason ? 'run-data-cleanup-unavailable' : undefined}
        onClick={() => {
          cleanup.reset();
          setOpen(true);
        }}
      >
        {t('runDataCleanupAction')}
      </Button>
      {reason ? (
        <p id="run-data-cleanup-unavailable" className="max-w-72 text-xs text-muted-foreground">
          {t(UNAVAILABLE[reason])}
        </p>
      ) : null}
      {!open ? error : null}
      <ConfirmDangerous
        key={run.id}
        open={open && eligible}
        onOpenChange={setOpen}
        title={t('runDataCleanupAction')}
        description={t('runDataCleanupDescription', { run: run.id })}
        confirmWord={run.id}
        confirmLabel={t('runDataCleanupAction')}
        consequences={[
          t('runDataCleanupErasure'),
          t('runDataCleanupPreserved'),
          t('runDataCleanupOutsideScope'),
          t('runDataCleanupFence'),
        ]}
        pending={cleanup.isPending}
        extra={error}
        onConfirm={() => {
          if (eligible) cleanup.mutate();
        }}
      />
    </div>
  );
}
