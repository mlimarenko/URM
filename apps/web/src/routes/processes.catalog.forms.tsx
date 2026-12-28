import { useState } from 'react';
import { Link, Outlet, createFileRoute, useNavigate, useRouterState } from '@tanstack/react-router';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Pencil, Plus } from 'lucide-react';
import { toast } from 'sonner';
import { api, type ApiError, type FormSummary } from '@/api';
import { AppShell } from '@/components/urm/app-shell';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { RowActionBar } from '@/components/urm/row-actions';
import { Mono, Panel, Pill, FormActions } from '@/components/urm/primitives';
import { EmptyState, NoPermission, QueryBoundary } from '@/components/urm/states';
import { useSession } from '@/hooks/use-session';
import { formatDateTime } from '@/lib/format';
import { DEFAULT_PAGE_SIZE } from '@/lib/pagination';
import { encodeTableFilters, parseTableFilters, validateTableSearch } from '@/lib/table-filters';
import { translate, documentLanguage, useText } from '@/i18n/messages';
import { Input } from '@/components/ui/input';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { CatalogScopeNote, CatalogTabs } from '@/components/forms/catalog-tabs';
import { FORM_NAME_PATTERN } from '@/components/forms/form-editor-model';

const labelClass = 'text-xs font-medium text-muted-foreground';
const FORM_NAME_MAX_LENGTH = 80;
const FORM_TITLE_MAX_LENGTH = 160;

export type FormNameProblem = 'format' | 'length';

/** The reason `name` is not a valid form slug, or `undefined` when it is. */
export function formNameProblem(name: string): FormNameProblem | undefined {
  if (name.length > FORM_NAME_MAX_LENGTH) return 'length';
  if (!FORM_NAME_PATTERN.test(name)) return 'format';
  return undefined;
}

export const Route = createFileRoute('/processes/catalog/forms')({
  validateSearch: validateTableSearch,
  head: () => ({
    meta: [
      { title: translate('metaFormsTitle', documentLanguage()) },
      {
        name: 'description',
        content: translate('metaFormsDescription', documentLanguage()),
      },
      { property: 'og:title', content: translate('metaFormsTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaFormsOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: FormsRoute,
});

function FormsRoute() {
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  return pathname === '/processes/catalog/forms' || pathname === '/processes/catalog/forms/' ? (
    <FormsCatalogPage />
  ) : (
    <Outlet />
  );
}

function buildFormColumns({
  t,
}: Readonly<{ t: ReturnType<typeof useText> }>): DataColumn<FormSummary>[] {
  return [
    {
      id: 'title',
      header: t('formTitle'),
      required: true,
      filter: { kind: 'text' },
      cell: (form) => {
        const title = form.title.trim() === '' ? form.name : form.title.trim();
        return (
          <Link
            to="/processes/catalog/forms/$name"
            params={{ name: form.name }}
            className="text-sm text-foreground [overflow-wrap:anywhere]"
          >
            {title}
          </Link>
        );
      },
    },
    {
      id: 'name',
      header: t('formFieldName'),
      filter: { kind: 'text' },
      cell: (form) => <Mono>{form.name}</Mono>,
    },
    {
      id: 'state',
      header: t('columnStatus'),
      required: true,
      filter: {
        kind: 'select',
        options: [
          { value: 'published', label: t('formStatePublished') },
          { value: 'draft', label: t('formStateDraft') },
        ],
      },
      className: 'whitespace-nowrap',
      cell: (form) => (
        <Pill tone={form.published ? 'ok' : 'warn'}>
          {form.published ? t('formStatePublished') : t('formStateDraft')}
        </Pill>
      ),
    },
    {
      id: 'changed',
      header: t('attrChangedAt'),
      filter: { kind: 'date' },
      className: 'whitespace-nowrap tabular-nums',
      cell: (form) => <Mono>{formatDateTime(form.updated_at)}</Mono>,
    },
    {
      id: 'actions',
      header: t('tableActions'),
      required: true,
      className: 'w-px whitespace-nowrap text-right',
      cell: (form) => (
        <RowActionBar
          menuLabel={t('entityActions', { name: form.title || form.name })}
          inline={[
            {
              id: 'edit',
              label: t('processesEdit'),
              icon: <Pencil className="size-4" aria-hidden="true" />,
              link: <Link to="/processes/catalog/forms/$name" params={{ name: form.name }} />,
            },
          ]}
        />
      ),
    },
  ];
}

function FormsCatalogPage() {
  const t = useText();
  const { can } = useSession();
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const search = Route.useSearch();
  const page = search.page ?? 1;
  const pageSize = search.pageSize ?? DEFAULT_PAGE_SIZE;
  const filters = search.filters;
  const [createOpen, setCreateOpen] = useState(false);
  const [name, setName] = useState('');
  const [title, setTitle] = useState('');
  const [attempted, setAttempted] = useState(false);

  const nameProblem = name === '' ? undefined : formNameProblem(name);
  let nameError: string | undefined;
  if (nameProblem === 'length') nameError = t('formsNameTooLong', { max: FORM_NAME_MAX_LENGTH });
  else if (nameProblem === 'format') nameError = t('formsNameInvalid');

  const titleMissing = title.trim() === '';
  const titleError = attempted && titleMissing ? t('formsTitleRequired') : undefined;
  const titleInvalid = title.trim().length > FORM_TITLE_MAX_LENGTH;

  const forms = useQuery({
    queryKey: ['forms', { limit: pageSize, offset: (page - 1) * pageSize, filters }],
    queryFn: () =>
      api.listForms({
        limit: pageSize,
        offset: (page - 1) * pageSize,
        ...(filters ? { filters } : {}),
      }),
    enabled: can('templates.publish'),
  });

  const create = useMutation({
    mutationFn: () =>
      api.createForm({
        name: name.trim(),
        schema: {
          type: 'object',
          title: title.trim(),
          properties: {},
          required: [],
          additionalProperties: false,
        },
      }),
    onSuccess: (detail) => {
      toast.success(t('formsCreated'));
      setCreateOpen(false);
      const createdName = detail.name;
      setName('');
      setTitle('');
      setAttempted(false);
      void queryClient.invalidateQueries({ queryKey: ['forms'] });
      // Созданный черновик открывается сразу, без лишнего клика в списке.
      void navigate({ to: '/processes/catalog/forms/$name', params: { name: createdName } });
    },
    onError: (error: ApiError) => {
      toast.error(error.status === 409 ? t('formsNameConflict') : t('formsCreateFailed'));
    },
  });

  const columns = buildFormColumns({ t });

  if (!can('templates.publish')) {
    return (
      <AppShell title={t('formsTitle')}>
        <NoPermission permission="templates.publish" />
      </AppShell>
    );
  }

  return (
    <AppShell
      title={t('formsTitle')}
      actions={
        <Button
          variant="default"
          onClick={() => {
            setCreateOpen(true);
          }}
        >
          <Plus className="size-3.5" aria-hidden="true" /> {t('formsNewAction')}
        </Button>
      }
    >
      <CatalogTabs />
      <CatalogScopeNote />

      <Panel>
        <QueryBoundary query={forms} rows={6}>
          {(collection) => (
            <DataTable
              id="catalog-forms"
              label={t('formsTitle')}
              columns={columns}
              data={collection.items}
              rowKey={(form) => form.id}
              rowLabel={(form) => (form.title.trim() === '' ? form.name : form.title.trim())}
              emptyState={<EmptyState title={t('formsEmptyTitle')} hint={t('formsEmptyHint')} />}
              columnFilters={parseTableFilters(search.filters)}
              onColumnFiltersChange={(next) => {
                void navigate({
                  to: Route.fullPath,
                  search: { ...search, filters: encodeTableFilters(next), page: undefined },
                });
              }}
              pagination={{
                page,
                pageSize,
                total: collection.total,
                onPageChange: (next) => {
                  void navigate({ to: Route.fullPath, search: { ...search, page: next } });
                },
                onPageSizeChange: (size) => {
                  void navigate({
                    to: Route.fullPath,
                    search: { ...search, page: undefined, pageSize: size },
                  });
                },
              }}
            />
          )}
        </QueryBoundary>
      </Panel>

      <Dialog open={createOpen} onOpenChange={setCreateOpen}>
        <DialogContent className="max-w-md">
          <DialogHeader>
            <DialogTitle className="text-foreground">{t('formsNewTitle')}</DialogTitle>
            <DialogDescription className="text-muted-foreground">
              {t('formsNewDescription')}
            </DialogDescription>
          </DialogHeader>
          <label className="block">
            <span className={labelClass}>{t('formsNameLabel')}</span>
            <Input
              value={name}
              maxLength={FORM_NAME_MAX_LENGTH}
              placeholder="onboarding"
              aria-invalid={nameError !== undefined}
              aria-describedby={nameError === undefined ? undefined : 'form-name-error'}
              className="mt-1 w-full font-mono text-sm"
              onChange={(e) => {
                setName(e.target.value);
              }}
            />
            {nameError ? (
              <p id="form-name-error" role="alert" className="mt-1 text-xs text-danger">
                {nameError}
              </p>
            ) : null}
          </label>
          <label className="block">
            <span className={labelClass}>{t('formsTitleLabel')}</span>
            <Input
              value={title}
              maxLength={FORM_TITLE_MAX_LENGTH}
              aria-invalid={titleError !== undefined}
              className="mt-1 w-full text-sm"
              onChange={(e) => {
                setTitle(e.target.value);
              }}
            />
            {titleError ? (
              <p role="alert" className="mt-1 text-xs text-danger">
                {titleError}
              </p>
            ) : null}
          </label>
          <FormActions
            onCancel={() => {
              setCreateOpen(false);
              setAttempted(false);
            }}
            onSubmit={() => {
              setAttempted(true);
              if (nameError !== undefined || name === '' || titleMissing || titleInvalid) return;
              create.mutate();
            }}
            submitLabel={t('formsCreate')}
            disabled={!name || nameError !== undefined || titleInvalid || create.isPending}
          />
        </DialogContent>
      </Dialog>
    </AppShell>
  );
}
