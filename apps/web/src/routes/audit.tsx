import { Input } from '@/components/ui/input';
import { Button } from '@/components/ui/button';
import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import { toast } from 'sonner';
import { Download } from 'lucide-react';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { api, type ApiError } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { AuditTable } from '@/components/urm/audit-table';
import { Panel, PanelHeader } from '@/components/urm/primitives';
import { NoPermission, QueryBoundary } from '@/components/urm/states';
import { useSession } from '@/hooks/use-session';
import { useLanguage } from '@/i18n/context';
import { translate, documentLanguage, useText } from '@/i18n/messages';
import { DEFAULT_PAGE_SIZE } from '@/lib/pagination';
import { canonicalTableSearch, serverTableState } from '@/lib/table-filters';
import { auditActionLabel } from '@/lib/vocabulary';

export const Route = createFileRoute('/audit')({
  validateSearch: (
    search: Record<string, unknown>,
  ): {
    action?: string | undefined;
    actor?: string | undefined;
    page?: number | undefined;
    pageSize?: number | undefined;
    filters?: string | undefined;
  } => ({
    action: typeof search.action === 'string' && search.action ? search.action : undefined,
    actor: typeof search.actor === 'string' && search.actor ? search.actor : undefined,
    ...canonicalTableSearch(search),
  }),
  head: () => ({
    meta: [
      { title: translate('metaAuditTitle', documentLanguage()) },
      {
        name: 'description',
        content: translate('metaAuditDescription', documentLanguage()),
      },
      { property: 'og:title', content: translate('metaAuditTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaAuditOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: AuditPage,
});

function AuditPage() {
  const t = useText();
  const { language } = useLanguage();
  const search = Route.useSearch();
  const navigate = useNavigate({ from: Route.fullPath });
  const { can } = useSession();
  const [actorTerm, setActorTerm] = useState(search.actor ?? '');
  const [exporting, setExporting] = useState(false);
  const page = search.page ?? 1;
  const pageSize = search.pageSize ?? DEFAULT_PAGE_SIZE;
  const filters = search.filters;

  useEffect(() => {
    const timer = setTimeout(() => {
      if ((search.actor ?? '') !== actorTerm.trim()) {
        void navigate({
          search: { ...search, actor: actorTerm.trim() || undefined, page: undefined },
        });
      }
    }, 300);
    return () => {
      clearTimeout(timer);
    };
  }, [actorTerm, search, navigate]);

  const events = useQuery({
    queryKey: ['audit', { action: search.action, actor: search.actor, page, pageSize, filters }],
    queryFn: () =>
      api.listAuditEvents({
        action: search.action,
        actor: search.actor,
        filters,
        limit: pageSize,
        offset: (page - 1) * pageSize,
      }),
    enabled: can('audit.read'),
    placeholderData: keepPreviousData,
  });

  const exportEvents = async (format: 'json' | 'csv') => {
    setExporting(true);
    try {
      const blob = await api.exportAudit({
        format,
        action: search.action,
        actor: search.actor,
        ...(filters ? { filters } : {}),
      });
      const url = URL.createObjectURL(blob);
      const link = document.createElement('a');
      link.href = url;
      link.download = `urm-audit.${format}`;
      link.click();
      URL.revokeObjectURL(url);
    } catch (error) {
      toast.error((error as ApiError).message);
    } finally {
      setExporting(false);
    }
  };

  if (!can('audit.read')) {
    return (
      <AppShell title={t('auditTitle')}>
        <NoPermission permission="audit.read" />
      </AppShell>
    );
  }

  return (
    <AppShell
      title={t('auditTitle')}
      actions={
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button variant="outline" aria-busy={exporting}>
              <Download className="size-3.5" aria-hidden="true" /> {t('auditExport')}
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            <DropdownMenuItem
              disabled={exporting}
              onSelect={() => {
                void exportEvents('csv');
              }}
            >
              CSV
            </DropdownMenuItem>
            <DropdownMenuItem
              disabled={exporting}
              onSelect={() => {
                void exportEvents('json');
              }}
            >
              JSON
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      }
    >
      <Panel>
        <PanelHeader
          actions={
            <div className="flex flex-wrap items-center gap-2">
              {search.action ? (
                <Button
                  type="button"
                  variant="secondary"
                  size="sm"
                  aria-label={`${t('clearFilter')}: ${t('columnEvent')}`}
                  onClick={() => {
                    void navigate({ search: { ...search, action: undefined, page: undefined } });
                  }}
                >
                  {auditActionLabel(search.action, language)} ×
                </Button>
              ) : null}
              <Input
                value={actorTerm}
                onChange={(e) => {
                  setActorTerm(e.target.value);
                }}
                placeholder={t('auditActorPlaceholder')}
                aria-label={t('auditActorPlaceholder')}
                className="w-44 text-xs max-sm:w-full"
              />
            </div>
          }
        />

        <QueryBoundary query={events} rows={10}>
          {(collection) => {
            const tableState = serverTableState(search, navigate, {
              page,
              pageSize,
              total: collection.total,
            });
            return <AuditTable collection={collection} tableState={tableState} />;
          }}
        </QueryBoundary>
      </Panel>
    </AppShell>
  );
}
