import { useState } from 'react';
import { useMutation } from '@tanstack/react-query';
import { api, ApiError, ApiValidationError, type Violation } from '@/api';
import { useText } from '@/i18n/messages';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog';

interface Candidate {
  revision: number;
  changed: boolean;
  candidate_fingerprint: string;
}
export function ProcessPins({
  name,
  revision,
  blocked,
  pending,
  onRefresh,
  onViolations,
  onReload,
}: Readonly<{
  name: string;
  revision: number;
  blocked: boolean;
  pending: boolean;
  onRefresh: (candidate: Candidate) => Promise<unknown>;
  onViolations: (violations: Violation[]) => void;
  onReload: () => void;
}>) {
  const t = useText();
  const [candidate, setCandidate] = useState<Candidate | null>(null);
  const [confirmation, setConfirmation] = useState<Candidate | null>(null);
  const [error, setError] = useState<'conflict' | 'failed' | null>(null);
  const preview = useMutation({
    mutationFn: (expected: number) => api.previewTemplatePins(name, expected),
    onMutate: () => {
      setCandidate(null);
      setError(null);
    },
    onSuccess: (result, expected) => {
      if (result.revision === expected) setCandidate(result);
      else setError('conflict');
    },
    onError: (err) => {
      if (err instanceof ApiValidationError) onViolations(err.violations);
      setError(err instanceof ApiError && err.status === 409 ? 'conflict' : 'failed');
    },
  });
  const current = candidate?.revision === revision && !blocked ? candidate : null;
  const busy = pending || preview.isPending;
  return (
    <div className="flex flex-col items-start gap-3 text-sm">
      <p className="text-muted-foreground">{t('pinsImpact')}</p>
      {blocked ? <p>{t('pinsBlocked')}</p> : null}
      <Button
        variant="outline"
        size="sm"
        disabled={blocked || busy}
        onClick={() => {
          preview.mutate(revision);
        }}
      >
        {t('pinsPreview')}
      </Button>
      {preview.isPending ? <output className="block">{t('pinsPending')}</output> : null}
      {error ? <p role="alert">{t(error === 'conflict' ? 'pinsConflict' : 'pinsFailed')}</p> : null}
      {error === 'conflict' && !blocked ? (
        <Button variant="outline" size="sm" disabled={busy} onClick={onReload}>
          {t('formStaleReload')}
        </Button>
      ) : null}
      {current ? (
        <>
          <p>{t(current.changed ? 'pinsChanged' : 'pinsCurrent')}</p>
          <p className="break-all">
            {t('pinsFingerprint', { fingerprint: current.candidate_fingerprint })}
          </p>
          <Button
            size="sm"
            disabled={busy || !current.changed}
            onClick={() => {
              setConfirmation(current);
            }}
          >
            {t('pinsUpdate')}
          </Button>
        </>
      ) : null}
      <Dialog
        open={confirmation !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmation(null);
        }}
      >
        <DialogContent>
          <DialogTitle>{t('pinsConfirm')}</DialogTitle>
          <DialogDescription>{t('pinsImpact')}</DialogDescription>
          {confirmation ? (
            <p className="break-all text-sm">
              {t('pinsFingerprint', { fingerprint: confirmation.candidate_fingerprint })}
            </p>
          ) : null}
          <Button
            disabled={
              busy || blocked || confirmation?.revision !== revision || confirmation !== current
            }
            onClick={() => {
              if (
                !confirmation ||
                blocked ||
                busy ||
                confirmation.revision !== revision ||
                confirmation !== current
              )
                return;
              const frozen = confirmation;
              setConfirmation(null);
              void onRefresh(frozen).then(
                () => {
                  setCandidate(null);
                },
                (err: unknown) => {
                  setCandidate(null);
                  setError(err instanceof ApiError && err.status === 409 ? 'conflict' : 'failed');
                },
              );
            }}
          >
            {t('pinsConfirmAction')}
          </Button>
        </DialogContent>
      </Dialog>
    </div>
  );
}
