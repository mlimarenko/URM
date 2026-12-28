import { useState, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Search, X } from 'lucide-react';
import { api, type TemplateListItem } from '@/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Dialog, DialogContent, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { useSession } from '@/hooks/use-session';
import { useText } from '@/i18n/messages';
import { ProcessLaunchDialog, type LaunchContext } from './process-launch-dialog';
import { ErrorState, NoPermission, SkeletonRows } from './states';

/** A resource launch keeps only the choices that accept its resource type. */
function acceptsContext(item: TemplateListItem, context: LaunchContext | undefined): boolean {
  if (context?.kind !== 'resource') return true;
  const accepts = item.resource_context?.accepts;
  return (
    Array.isArray(accepts) &&
    accepts.some((accept) => accept.resource_type === context.ref.resource_type)
  );
}

function publishedChoices(
  items: readonly TemplateListItem[] | undefined,
  context: LaunchContext | undefined,
): TemplateListItem[] {
  return (items ?? []).filter((item) => item.published && acceptsContext(item, context));
}

function matchesQuery(item: TemplateListItem, query: string): boolean {
  return (
    item.name.toLocaleLowerCase().includes(query) ||
    (item.display_title || item.name).toLocaleLowerCase().includes(query)
  );
}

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
  const [search, setSearch] = useState('');
  const changeOpen = (next: boolean) => {
    if (!next) {
      setCatalog(true);
      setSearch('');
    }
    onOpenChange(next);
  };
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
  const published = publishedChoices(choices.data, context);
  const query = search.trim().toLocaleLowerCase();
  const filtered = published.filter((item) => matchesQuery(item, query));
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
          changeOpen(next);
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
        <div className="relative min-w-0">
          <Search
            className="pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
            aria-hidden="true"
          />
          <Input
            value={search}
            onChange={(event) => {
              setSearch(event.target.value);
            }}
            placeholder={t('processesSearchPlaceholder')}
            aria-label={t('processesSearchPlaceholder')}
            className="h-9 pl-9 pr-8"
          />
          {search ? (
            <Button
              type="button"
              variant="ghost"
              size="icon"
              aria-label={t('clearSearch')}
              className="absolute right-1 top-1/2 size-7 -translate-y-1/2 text-muted-foreground hover:text-foreground"
              onClick={() => {
                setSearch('');
              }}
            >
              <X className="size-3.5" aria-hidden="true" />
            </Button>
          ) : null}
        </div>
        {filtered.length === 0 ? (
          <p className="text-sm text-muted-foreground" role="status">
            {t('tableFilterNoMatch')}
          </p>
        ) : null}
        {filtered.map((item) => (
          <Button
            key={item.name}
            type="button"
            variant="outline"
            className="h-auto min-h-11 flex-col items-start gap-0 whitespace-normal text-left text-foreground"
            onClick={() => {
              setSelected(item.name);
              setCatalog(false);
            }}
          >
            <span className="min-w-0 break-words">{item.display_title || item.name}</span>{' '}
            {item.display_title && item.display_title !== item.name ? (
              <span className="min-w-0 break-all text-xs text-muted-foreground">{item.name}</span>
            ) : null}
          </Button>
        ))}
      </div>
    );
  }
  return (
    <>
      {launchDialog}
      <Dialog open={open && catalog} onOpenChange={changeOpen}>
        <DialogContent
          aria-describedby={undefined}
          className="max-h-[90dvh] overflow-y-auto sm:max-w-xl"
        >
          <DialogHeader>
            <DialogTitle>{t('accessLaunchProcess')}</DialogTitle>
          </DialogHeader>
          {content}
        </DialogContent>
      </Dialog>
    </>
  );
}
