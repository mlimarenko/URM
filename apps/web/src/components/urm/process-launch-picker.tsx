import { useState, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { api } from '@/api';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { useSession } from '@/hooks/use-session';
import { useText } from '@/i18n/messages';
import { ProcessLaunchDialog, type LaunchContext } from './process-launch-dialog';
import { ErrorState, NoPermission, SkeletonRows } from './states';

/** Launching uses the existing pinned form. Reading published choices is not
 * permission to edit a process or a shortcut to an access mutation. */
export function ProcessLaunchPicker({
  open,
  onOpenChange,
  context,
}: Readonly<{ open: boolean; onOpenChange: (open: boolean) => void; context?: LaunchContext }>) {
  const t = useText();
  const { can } = useSession();
  const permitted = can('runs.start') && (context?.kind !== 'resource' || can('sources.manage'));
  const [selected, setSelected] = useState<string | null>(null);
  const [catalog, setCatalog] = useState(true);
  const choices = useQuery({
    queryKey: [
      'templates',
      {
        published_only: true,
        resource_observation_id: context?.kind === 'resource' ? context.observation_id : undefined,
      },
    ],
    queryFn: () =>
      api.listTemplates({
        published_only: true,
        ...(context?.kind === 'resource'
          ? { resource_observation_id: context.observation_id }
          : {}),
      }),
    enabled: permitted && open,
  });
  const published =
    choices.data?.filter(
      (item) =>
        item.published &&
        (context?.kind !== 'resource' ||
          (Array.isArray(item.resource_context?.accepts) &&
            item.resource_context.accepts.some(
              (accept) => accept.resource_type === context.ref.resource_type,
            ))),
    ) ?? [];
  const launchDialog =
    selected && permitted ? (
      <ProcessLaunchDialog
        open={open && !catalog}
        name={selected}
        intent={{ kind: 'run' }}
        context={context}
        onBack={() => {
          setCatalog(true);
        }}
        onOpenChange={(next) => {
          if (!next) setCatalog(true);
          onOpenChange(next);
        }}
      />
    ) : null;
  let content: ReactNode;
  if (!permitted) {
    content = <NoPermission permission={can('runs.start') ? 'sources.manage' : 'runs.start'} />;
  } else if (choices.isPending) {
    content = <SkeletonRows rows={3} />;
  } else if (choices.isError) {
    content = (
      <ErrorState
        error={choices.error}
        onRetry={() => {
          void choices.refetch();
        }}
      />
    );
  } else if (published.length === 0) {
    content = <p className="text-sm text-muted-foreground">{t('accessNoPublishedProcesses')}</p>;
  } else {
    content = (
      <div className="flex min-w-0 flex-col gap-2">
        {published.map((item) => (
          <Button
            key={item.name}
            aria-label={item.name}
            type="button"
            variant="outline"
            className="h-auto min-h-9 justify-between whitespace-normal text-left"
            onClick={() => {
              setSelected(item.name);
              setCatalog(false);
            }}
          >
            <span className="min-w-0 break-words">{item.name}</span>
          </Button>
        ))}
      </div>
    );
  }
  return (
    <>
      {launchDialog}
      <Dialog open={open && catalog} onOpenChange={onOpenChange}>
        <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-xl">
          <DialogHeader>
            <DialogTitle>{t('accessLaunchProcess')}</DialogTitle>
            <DialogDescription>{t('accessChooseProcessHint')}</DialogDescription>
          </DialogHeader>
          {content}
        </DialogContent>
      </Dialog>
    </>
  );
}
