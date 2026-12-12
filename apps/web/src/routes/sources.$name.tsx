import { useState, type ReactNode } from 'react';
import { createFileRoute, Link, useNavigate } from '@tanstack/react-router';
import { Button } from '@/components/ui/button';
import { AppShell } from '@/components/urm/app-shell';
import { SourceDialog } from '@/components/urm/source-dialog';
import { ResourceWorkspace } from '@/components/urm/resource-workspace';
import {
  SavedResourceOperationView,
  type SavedResourceOperation,
} from '@/components/urm/resource-operation-editor';
import { EmptyState, ErrorState, NoPermission, SkeletonRows } from '@/components/urm/states';
import { useSession } from '@/hooks/use-session';
import { useSourceCatalog } from '@/hooks/use-source-catalog';
import { useText } from '@/i18n/messages';

export const Route = createFileRoute('/sources/$name')({
  validateSearch: (
    search: Record<string, unknown>,
  ): { operation_id?: string; batch_id?: string } => ({
    ...(search.operation_id === undefined
      ? {}
      : { operation_id: typeof search.operation_id === 'string' ? search.operation_id : '' }),
    ...(search.batch_id === undefined
      ? {}
      : { batch_id: typeof search.batch_id === 'string' ? search.batch_id : '' }),
  }),
  component: SourceResourcesPage,
});

/** The operation id wins over the batch id: both are optional and never both set. */
function savedOperationFromSearch(search: {
  operation_id?: string;
  batch_id?: string;
}): SavedResourceOperation | null {
  if (search.operation_id !== undefined) {
    const id = search.batch_id === undefined ? search.operation_id : '';
    return { kind: 'operation', id };
  }
  if (search.batch_id !== undefined) return { kind: 'batch', id: search.batch_id };
  return null;
}

function SourceResourcesPage() {
  const { name } = Route.useParams();
  const search = Route.useSearch();
  const navigate = useNavigate({ from: '/sources/$name' });
  const saved = savedOperationFromSearch(search);
  const save = (item: SavedResourceOperation) => {
    void navigate({
      replace: true,
      search: item.kind === 'operation' ? { operation_id: item.id } : { batch_id: item.id },
    });
  };
  const t = useText();
  const { can } = useSession();
  const [configure, setConfigure] = useState(false);
  const { sources, providers, source } = useSourceCatalog(can, name);
  const provider = providers.data?.find((item) => item.kind === source?.kind);
  let content: ReactNode;
  if (!can('sources.manage')) {
    content = <NoPermission permission="sources.manage" />;
  } else if (sources.isPending || providers.isPending) {
    content = <SkeletonRows />;
  } else if (sources.error) {
    content = <ErrorState error={sources.error} onRetry={sources.refetch} />;
  } else if (providers.error) {
    content = <ErrorState error={providers.error} onRetry={providers.refetch} />;
  } else if (!source) {
    content = <EmptyState title={t('resourceNotFound')} />;
  } else if (!provider?.resources) {
    content = <EmptyState title={t('resourcesUnsupported')} />;
  } else if (saved) {
    content = (
      <SavedResourceOperationView
        key={`${source.id}:${saved.kind}:${saved.id}`}
        source={source}
        types={provider.resources.types}
        saved={saved}
        onSaved={save}
        onClose={() => {
          void navigate({ replace: true, search: {} });
        }}
      />
    );
  } else {
    content = (
      <ResourceWorkspace
        key={source.id}
        source={source}
        types={provider.resources.types}
        onSaved={save}
      />
    );
  }
  return (
    <AppShell
      title={source?.name ?? name}
      actions={
        <div className="flex flex-wrap gap-2">
          <Button asChild variant="outline" size="sm">
            <Link to="/sources">{t('resourceBack')}</Link>
          </Button>
          {source ? (
            <Button
              size="sm"
              onClick={() => {
                setConfigure(true);
              }}
            >
              {t('sourceConfigure')}
            </Button>
          ) : null}
        </div>
      }
    >
      {content}
      {configure && source ? (
        <SourceDialog open onOpenChange={setConfigure} source={source} />
      ) : null}
    </AppShell>
  );
}
