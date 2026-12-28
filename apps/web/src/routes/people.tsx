import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { Button } from '@/components/ui/button';
import { createFileRoute, Link, Outlet, useNavigate, useRouterState } from '@tanstack/react-router';
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useState, type ReactNode } from 'react';
import { toast } from 'sonner';
import { Check, Plus, Search, UserPlus, X, History, KeyRound, ArrowUpRight } from 'lucide-react';
import {
  api,
  ApiError,
  ApiValidationError,
  type PersonCreateRequest,
  type PersonRequest,
  type PersonSummary,
  type Source,
} from '@/api';
import { cn } from '@/lib/utils';
import { avatarTone, getInitials } from '@/lib/avatar';
import { AppShell } from '@/components/urm/app-shell';
import { FilterSelect, ListTabs } from '@/components/urm/list-controls';
import { DataTable, type DataColumn } from '@/components/urm/data-table';
import { PeopleBulkGrantDialog } from '@/components/urm/people-bulk-grant-dialog';
import { RowActionBar } from '@/components/urm/row-actions';
import { isSourceId } from '@/lib/sourceOptions';
import { Panel, PanelHeader, Pill, FormActions } from '@/components/urm/primitives';
import { EmptyState, ErrorState, NoPermission, SkeletonRows } from '@/components/urm/states';
import { useSession } from '@/hooks/use-session';
import { SourceCreateButton } from '@/components/urm/source-dialog';
import { documentLanguage, translate, translateIssue, useText } from '@/i18n/messages';
import { useLanguage, type Language } from '@/i18n/context';
import { formatDate, formatDateTime } from '@/lib/format';
import { pageFromSearch, pageSizeFromSearch, DEFAULT_PAGE_SIZE } from '@/lib/pagination';
import { encodeTableFilters, parseTableFilters, serverColumnFilters } from '@/lib/table-filters';
import { personRequestStateLabel, sourceTypeLabel } from '@/lib/vocabulary';
import { useSectionTitle } from '@/navigation';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';

const PERSON_REQUEST_STATES = [
  'pending_approval',
  'approved',
  'created',
  'rejected',
  'failed',
] as const;
export type PersonRequestStateFilter = (typeof PERSON_REQUEST_STATES)[number];
export type PeopleView = 'list' | 'requests';

const isRequestState = (value: unknown): value is PersonRequestStateFilter =>
  typeof value === 'string' && (PERSON_REQUEST_STATES as readonly string[]).includes(value);

export type PersonStatusFilter = 'active' | 'disabled' | 'retired';

export const Route = createFileRoute('/people')({
  validateSearch: (
    search: Record<string, unknown>,
  ): {
    q?: string | undefined;
    source?: string | undefined;
    status?: PersonStatusFilter | undefined;
    pageSize?: number | undefined;
    page?: number | undefined;
    view?: PeopleView | undefined;
    state?: PersonRequestStateFilter | undefined;
    filters?: string | undefined;
  } => ({
    q: typeof search.q === 'string' && search.q ? search.q : undefined,
    source: isSourceId(search.source) ? search.source : undefined,
    status:
      search.status === 'active' || search.status === 'disabled' || search.status === 'retired'
        ? search.status
        : undefined,
    pageSize:
      typeof search.pageSize === 'number' || typeof search.pageSize === 'string'
        ? pageSizeFromSearch(search.pageSize)
        : undefined,
    page: pageFromSearch(search.page),
    view: search.view === 'requests' ? 'requests' : undefined,
    state: isRequestState(search.state) ? search.state : undefined,
    filters: encodeTableFilters(parseTableFilters(search.filters)),
  }),
  head: () => ({
    meta: [
      { title: translate('metaPeopleTitle', documentLanguage()) },
      { name: 'description', content: translate('metaPeopleDescription', documentLanguage()) },
      { property: 'og:title', content: translate('metaPeopleTitle', documentLanguage()) },
      {
        property: 'og:description',
        content: translate('metaPeopleOgDescription', documentLanguage()),
      },
      { property: 'og:type', content: 'website' },
      { name: 'twitter:card', content: 'summary' },
    ],
  }),
  component: PeopleRoute,
});

function PeopleRoute() {
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  return pathname === '/people' || pathname === '/people/' ? <PeoplePage /> : <Outlet />;
}

type Field = keyof PersonCreateRequest;

/** Сообщение «заявка ждёт согласования» с переходом к списку заявок. */
function ApprovalNotice({ onOpen }: Readonly<{ onOpen: () => void }>) {
  const t = useText();
  return (
    <div className="rounded-md border border-warn/20 bg-warn/5 p-3 text-xs text-warn">
      <p className="font-medium">{t('peopleRequestAwaitingApproval')}</p>
      <p className="mt-1">{t('peopleRequestAwaitingApprovalHint')}</p>
      <Link
        to="/people"
        search={{ view: 'requests' }}
        className="mt-2 inline-block font-medium underline underline-offset-2"
        onClick={onOpen}
      >
        {t('peopleRequestOpenRequests')}
      </Link>
    </div>
  );
}

/** Нижняя часть диалога создания: ход заявки и кнопки. */
function CreateDialogStatus({
  failed,
  submissionError,
  requestError,
  onRetry,
  approvalPending,
  pending,
  sourcesPending,
  sourcesAllowed,
  sourcesError,
  creatableCount,
  onClose,
  onSubmit,
}: Readonly<{
  failed: boolean;
  submissionError: string | null;
  requestError: Error | null;
  onRetry: () => void;
  approvalPending: boolean;
  pending: boolean;
  sourcesPending: boolean;
  sourcesAllowed: boolean;
  sourcesError: boolean;
  creatableCount: number;
  onClose: () => void;
  onSubmit: () => void;
}>) {
  const t = useText();
  return (
    <>
      {failed ? (
        <p className="break-words rounded-md border border-danger/20 bg-danger/5 p-3 text-xs text-danger">
          {t('peopleSourceRejectedCreate')}
        </p>
      ) : null}
      {submissionError ? (
        <p role="alert" className="text-xs text-danger">
          {submissionError}
        </p>
      ) : null}
      {requestError ? <ErrorState error={requestError} onRetry={onRetry} compact /> : null}
      {approvalPending ? <ApprovalNotice onOpen={onClose} /> : null}
      {pending && !approvalPending ? (
        <p className="rounded-md border border-warn/20 bg-warn/5 p-3 text-xs text-warn">
          {t('peopleRequestPending')}
        </p>
      ) : null}
      {approvalPending ? (
        // Заявка принята и ждёт решения: создавать нечего, остаётся закрыть.
        <div className="flex justify-end">
          <Button type="button" variant="outline" size="sm" onClick={onClose}>
            {t('close')}
          </Button>
        </div>
      ) : (
        <FormActions
          onCancel={onClose}
          onSubmit={onSubmit}
          disabled={
            pending || sourcesPending || !sourcesAllowed || sourcesError || creatableCount === 0
          }
          submitLabel={pending ? t('peopleCreating') : t('create')}
        >
          <UserPlus className="size-3.5" />
        </FormActions>
      )}
    </>
  );
}

export function CreatePersonDialog({
  sources,
  sourcesError,
  sourcesPending,
  sourcesAllowed,
  onRetrySources,
  open,
  onOpenChange,
}: Readonly<{
  sources: Source[];
  sourcesError: Error | null;
  sourcesPending: boolean;
  sourcesAllowed: boolean;
  onRetrySources: () => void;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}>) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const t = useText();
  const { language } = useLanguage();
  const creatable = sources.filter((source) => source.can_create_person);
  const [form, setForm] = useState<PersonCreateRequest>({
    source_name: creatable[0]?.name ?? '',
    login: '',
    given_name: '',
    surname: '',
    mail: '',
  });
  const [fieldErrors, setFieldErrors] = useState<Record<string, string>>({});
  const [submissionError, setSubmissionError] = useState<string | null>(null);
  const [requestId, setRequestId] = useState<string | null>(null);
  const [approvalPending, setApprovalPending] = useState(false);
  const selectedSource = form.source_name.trim() ? form.source_name : (creatable[0]?.name ?? '');

  const requestState = useQuery({
    queryKey: ['people', 'request', requestId],
    queryFn: () => {
      if (!requestId) throw new Error('request not created');
      return api.getPersonRequest(requestId);
    },
    enabled: Boolean(requestId) && open,
    refetchInterval: (query) => (query.state.data?.state === 'pending' ? 1200 : false),
  });

  useEffect(() => {
    const data = requestState.data;
    if (data?.state !== 'created' || !data.person_id) return;
    toast.success(t('peopleCreated'));
    void queryClient.invalidateQueries({ queryKey: ['people'] });
    onOpenChange(false);
    void navigate({ to: '/people/$id', params: { id: data.person_id } });
  }, [requestState.data, navigate, onOpenChange, queryClient, t]);

  const create = useMutation({
    mutationFn: (input: PersonCreateRequest) => api.createPerson(input),
    onSuccess: ({ id, state }) => {
      setFieldErrors({});
      setSubmissionError(null);
      // Заявка на согласовании не ходит к источнику: опрашивать нечего, ждём решения.
      if (state === 'pending_approval') {
        setApprovalPending(true);
        setRequestId(null);
      } else {
        setRequestId(id);
      }
    },
    onError: (error: Error) => {
      if (error instanceof ApiValidationError) {
        setFieldErrors(error.fieldErrors);
      }
      setSubmissionError(createErrorMessage(error, t));
    },
  });

  const submit = () => {
    setSubmissionError(null);
    const parsed = api.createPersonSchema.safeParse({ ...form, source_name: selectedSource });
    if (!parsed.success) {
      const errors: Record<string, string> = {};
      for (const issue of parsed.error.issues) {
        const name = issue.path[0];
        if (typeof name === 'string' && !errors[name])
          errors[name] = translateIssue(issue.message, language);
      }
      setFieldErrors(errors);
      return;
    }
    setFieldErrors({});
    create.mutate(parsed.data);
  };

  const field = (name: Exclude<Field, 'source_name'>, label: string, type = 'text') => (
    <label className="block">
      <span className="text-xs font-medium text-muted-foreground">{label}</span>
      <Input
        type={type}
        value={form[name]}
        aria-invalid={Boolean(fieldErrors[name])}
        aria-describedby={fieldErrors[name] ? `create-${name}-error` : undefined}
        onChange={(event) => {
          setForm((previous) => ({ ...previous, [name]: event.target.value }));
        }}
        className="mt-1 w-full text-sm"
      />
      {fieldErrors[name] ? (
        <span
          id={`create-${name}-error`}
          role="alert"
          className="mt-1 block text-xs text-danger"
        >
          {fieldErrors[name]}
        </span>
      ) : null}
    </label>
  );

  const pending = create.isPending || approvalPending || requestState.data?.state === 'pending';
  let sourceFields: ReactNode;
  if (!sourcesAllowed) {
    sourceFields = <NoPermission permission="sources.manage" />;
  } else if (sourcesPending) {
    sourceFields = <SkeletonRows rows={2} />;
  } else if (sourcesError) {
    sourceFields = <ErrorState error={sourcesError} onRetry={onRetrySources} compact />;
  } else if (creatable.length === 0) {
    sourceFields = (
      <p className="rounded-md border border-unknown/20 bg-unknown/5 p-3 text-xs text-unknown">
        {t('peopleNoSource')}
      </p>
    );
  } else {
    // Пока заявка у источника, поля заморожены: правка не попадёт в уже отправленный запрос.
    sourceFields = (
      <fieldset disabled={pending} className="grid gap-3 disabled:opacity-70 sm:grid-cols-2">
        <label className="block sm:col-span-2">
          <span className="text-xs font-medium text-muted-foreground">{t('sourceLabel')}</span>
          <div className="mt-1 flex items-center gap-1.5">
            <Select
              value={selectedSource}
              onValueChange={(value) => {
                setForm((previous) => ({ ...previous, source_name: value }));
              }}
            >
              <SelectTrigger aria-label={t('sourceLabel')} className="flex-1 min-w-36">
                <SelectValue placeholder={t('sourceLabel')} />
              </SelectTrigger>
              <SelectContent>
                {creatable.map((source) => (
                  <SelectItem key={source.name} value={source.name}>
                    {source.name} · {sourceTypeLabel(source.kind, language)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            <SourceCreateButton />
          </div>
        </label>
        {field('given_name', t('fieldGivenName'))}
        {field('surname', t('fieldSurname'))}
        {field('login', t('fieldLogin'))}
        {field('mail', t('fieldMail'), 'email')}
      </fieldset>
    );
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-lg">
        <DialogHeader>
          <DialogTitle className="text-foreground">{t('peopleAddTitle')}</DialogTitle>
          <DialogDescription className="text-muted-foreground">
            {t('peopleAddDescription')}
          </DialogDescription>
        </DialogHeader>

        {sourceFields}

        <CreateDialogStatus
          failed={requestState.data?.state === 'failed'}
          submissionError={submissionError}
          requestError={requestState.error}
          onRetry={() => {
            void requestState.refetch();
          }}
          approvalPending={approvalPending}
          pending={pending}
          sourcesPending={sourcesPending}
          sourcesAllowed={sourcesAllowed}
          sourcesError={Boolean(sourcesError)}
          creatableCount={creatable.length}
          onClose={() => {
            onOpenChange(false);
          }}
          onSubmit={submit}
        />
      </DialogContent>
    </Dialog>
  );
}

/** Сообщение создания человека: текст сервера показываем только осмысленным кодом. */
function createErrorMessage(error: Error, t: ReturnType<typeof useText>): string {
  if (error instanceof ApiValidationError) return t('peopleCheckFields');
  if (error instanceof ApiError && error.status === 409) return t('peopleConflict');
  if (error instanceof ApiError && error.status === 400) return t('peopleRejected');
  if (error instanceof ApiError && error.status === 403) return t('peopleForbidden');
  return t('peopleCreateFailed');
}

const REQUEST_STATE_TONES: Record<string, 'warn' | 'brand' | 'ok' | 'danger' | 'unknown'> = {
  pending_approval: 'warn',
  approved: 'brand',
  created: 'ok',
  rejected: 'danger',
  failed: 'danger',
};

function RejectRequestDialog({
  request,
  onOpenChange,
  onReject,
  pending,
}: Readonly<{
  request: PersonRequest;
  onOpenChange: (open: boolean) => void;
  onReject: (reason: string) => void;
  pending: boolean;
}>) {
  const t = useText();
  const [reason, setReason] = useState('');
  const valid = reason.trim().length > 0;
  // Причина — требование контракта: без неё решение не отправляем, и кнопка
  // остаётся заблокированной, пока причина не набрана.
  const name = `${request.surname} ${request.given_name}`.trim();
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        onOpenChange(next);
      }}
    >
      <DialogContent className="max-w-md">
        <DialogHeader>
          <DialogTitle className="text-foreground">{t('requestsRejectTitle')}</DialogTitle>
          <DialogDescription className="text-muted-foreground">
            {t('requestsRejectDescription')}
          </DialogDescription>
        </DialogHeader>
        <p className="text-sm text-foreground">
          {name || request.login} · {request.source_name}
        </p>
        <label className="block">
          <span className="text-xs font-medium text-muted-foreground">{t('requestsReason')}</span>
          <Textarea
            value={reason}
            autoFocus
            aria-invalid={!valid}
            aria-describedby={!valid ? 'reject-reason-hint' : undefined}
            onChange={(event) => {
              setReason(event.target.value);
            }}
            className="mt-1 text-sm"
          />
          <span id="reject-reason-hint" className="mt-1 block text-xs text-muted-foreground">
            {t('requestsRejectReasonRequired')}
          </span>
        </label>
        <FormActions
          onCancel={() => {
            onOpenChange(false);
          }}
          onSubmit={() => {
            onReject(reason.trim());
          }}
          disabled={pending || !valid}
          submitLabel={t('requestsReject')}
        />
      </DialogContent>
    </Dialog>
  );
}

export function PersonRequests({
  state,
  page,
  pageSize = DEFAULT_PAGE_SIZE,
  onNavigate,
  filters,
}: Readonly<{
  state?: PersonRequestStateFilter | undefined;
  page: number;
  pageSize?: number;
  filters?: string | undefined;
  onNavigate: (next: {
    state?: PersonRequestStateFilter | undefined;
    page?: number | undefined;
    pageSize?: number | undefined;
    filters?: string | undefined;
  }) => void;
}>) {
  const t = useText();
  const { language } = useLanguage();
  const { can } = useSession();
  const queryClient = useQueryClient();
  const approver = can('people.approve');
  const [rejectTarget, setRejectTarget] = useState<PersonRequest | null>(null);
  const encodedFilters = filters;

  const requests = useQuery({
    queryKey: ['people', 'requests', state, page, pageSize, encodedFilters],
    queryFn: () =>
      api.listPersonRequests({
        ...(state ? { state } : {}),
        ...(encodedFilters ? { filters: encodedFilters } : {}),
        limit: pageSize,
        offset: (page - 1) * pageSize,
      }),
    enabled: can('people.create') || approver,
    retry: false,
    placeholderData: keepPreviousData,
  });

  const decide = useMutation({
    mutationFn: ({
      id,
      action,
      reason,
    }: {
      id: string;
      action: 'approve' | 'reject';
      reason?: string;
    }) =>
      action === 'approve'
        ? api.approvePersonRequest(id, reason)
        : api.rejectPersonRequest(id, reason ?? ''),
    onSuccess: (_result, variables) => {
      toast.success(variables.action === 'approve' ? t('requestsApproved') : t('requestsRejected'));
      setRejectTarget(null);
      void queryClient.invalidateQueries({ queryKey: ['people', 'requests'] });
    },
    onError: (error: Error) => {
      if (error instanceof ApiError && error.status === 409)
        toast.error(t('requestsAlreadyDecided'));
      else if (error instanceof ApiError && error.status === 403) toast.error(t('peopleForbidden'));
      else toast.error(t('requestsDecisionFailed'));
    },
  });

  if (!can('people.create') && !approver) return <NoPermission permission="people.create" />;

  const columns = buildRequestColumns({
    t,
    language,
    canApprove: approver,
    decidePending: decide.isPending,
    onApprove: (request) => {
      decide.mutate({ id: request.id, action: 'approve' });
    },
    onReject: (request) => {
      setRejectTarget(request);
    },
  });

  let rows: ReactNode;
  if (requests.isPending) {
    rows = <SkeletonRows rows={8} />;
  } else if (requests.error) {
    rows = <ErrorState error={requests.error} onRetry={requests.refetch} />;
  } else {
    rows = (
      <DataTable
        id="people.requests"
        label={t('tableRequests')}
        data={requests.data.items}
        rowKey={(request) => request.id}
        rowLabel={(request) => request.login}
        emptyState={<EmptyState title={t('requestsEmptyTitle')} hint={t('requestsEmptyHint')} />}
        columnFilters={parseTableFilters(filters)}
        onColumnFiltersChange={(next) => {
          onNavigate({ filters: encodeTableFilters(next), page: undefined });
        }}
        pagination={{
          page,
          pageSize,
          total: requests.data.total,
          disabled: requests.isFetching,
          onPageChange: (next) => {
            onNavigate({ page: next });
          },
          onPageSizeChange: (size) => {
            onNavigate({ pageSize: size, page: undefined });
          },
        }}
        columns={columns}
      />
    );
  }

  return (
    <Panel>
      {state ? (
        <PanelHeader
          actions={
            <FilterSelect
              label={t('requestsStateFilter')}
              value={state}
              options={[
                { value: 'all', label: t('requestsAnyState') },
                ...PERSON_REQUEST_STATES.map((value) => ({
                  value,
                  label: personRequestStateLabel(value, language),
                })),
              ]}
              onChange={(next) => {
                onNavigate({
                  state: next === 'all' ? undefined : (next as PersonRequestStateFilter),
                  page: undefined,
                });
              }}
            />
          }
        />
      ) : null}
      {rows}
      {rejectTarget ? (
        <RejectRequestDialog
          key={rejectTarget.id}
          request={rejectTarget}
          pending={decide.isPending}
          onOpenChange={(next) => {
            if (!next) setRejectTarget(null);
          }}
          onReject={(reason) => {
            decide.mutate({ id: rejectTarget.id, action: 'reject', reason });
          }}
        />
      ) : null}
    </Panel>
  );
}

function statusLabel(status: PersonStatusFilter, t: ReturnType<typeof useText>): string {
  switch (status) {
    case 'active':
      return t('statusActiveOnly');
    case 'disabled':
      return t('statusDisabledOnly');
    case 'retired':
      return t('statusRetiredOnly');
    default:
      return t('statusAll');
  }
}

function buildRequestColumns({
  t,
  language,
  canApprove,
  decidePending,
  onApprove,
  onReject,
}: Readonly<{
  t: ReturnType<typeof useText>;
  language: Language;
  canApprove: boolean;
  decidePending: boolean;
  onApprove: (request: PersonRequest) => void;
  onReject: (request: PersonRequest) => void;
}>): DataColumn<PersonRequest>[] {
  const columns: DataColumn<PersonRequest>[] = [
    {
      id: 'person',
      header: t('requestsForWhom'),
      required: true,
      filter: { kind: 'text' },
      cell: (request) => {
        const name = `${request.surname} ${request.given_name}`.trim() || request.login;
        if (request.state === 'created' && request.person_id) {
          return (
            <Link
              to="/people/$id"
              params={{ id: request.person_id }}
              className="font-medium hover:underline"
            >
              {name}
            </Link>
          );
        }
        return <span className="font-medium">{name}</span>;
      },
    },
    {
      id: 'login',
      header: t('tableLogin'),
      filter: { kind: 'text' },
      cell: (request) => request.login,
    },
    {
      id: 'source',
      header: t('sourceLabel'),
      filter: { kind: 'text' },
      cell: (request) => request.source_name,
    },
    {
      id: 'requester',
      header: t('requestsRequestedBy'),
      filter: { kind: 'text' },
      cell: (request) => request.requested_by?.display_name ?? request.requested_by?.subject ?? '—',
    },
    {
      id: 'date',
      header: t('tableDate'),
      filter: { kind: 'date' },
      defaultHidden: true,
      cell: (request) => formatDateTime(request.requested_at),
    },
    {
      id: 'status',
      header: t('tableStatus'),
      required: true,
      filter: {
        kind: 'select',
        options: PERSON_REQUEST_STATES.map((state) => ({
          value: state,
          label: personRequestStateLabel(state, language),
        })),
      },
      cell: (request) => (
        <div className="space-y-2">
          <Pill tone={REQUEST_STATE_TONES[request.state] ?? 'unknown'}>
            {personRequestStateLabel(request.state, language)}
          </Pill>
          {request.state === 'rejected' && request.reason ? (
            <p className="text-xs text-muted-foreground">
              {t('requestsReason')}: {request.reason}
            </p>
          ) : null}
          {request.state === 'failed' && request.error ? (
            <p className="text-xs text-danger">{request.error}</p>
          ) : null}
        </div>
      ),
    },
  ];
  if (canApprove) {
    columns.push({
      id: 'actions',
      header: t('tableActions'),
      required: true,
      className: 'w-px whitespace-nowrap text-right',
      cell: (request) =>
        request.state === 'pending_approval' ? (
          <RowActionBar
            menuLabel={t('entityActions', { name: request.login })}
            inline={[
              {
                id: 'approve',
                label: t('requestsApprove'),
                icon: <Check className="size-4" aria-hidden="true" />,
                tone: 'ok',
                disabled: decidePending,
                onSelect: () => {
                  onApprove(request);
                },
              },
              {
                id: 'reject',
                label: t('requestsReject'),
                icon: <X className="size-4" aria-hidden="true" />,
                tone: 'danger',
                disabled: decidePending,
                onSelect: () => {
                  onReject(request);
                },
              },
            ]}
          />
        ) : null,
    });
  }
  return columns;
}

function buildPeopleColumns({
  t,
  onGrant,
  history,
}: Readonly<{
  t: ReturnType<typeof useText>;
  onGrant: ((person: PersonSummary) => void) | undefined;
  history: boolean;
}>): DataColumn<PersonSummary>[] {
  return [
    {
      id: 'name',
      header: t('tablePerson'),
      required: true,
      filter: { kind: 'text' },
      cell: (person) => (
        <Link
          to="/people/$id"
          params={{ id: person.id }}
          className="inline-flex min-w-40 items-center gap-3 font-medium hover:underline"
        >
          <span
            className={cn(
              'flex size-8 shrink-0 items-center justify-center rounded-full text-xs font-semibold',
              avatarTone(person.display_name).bg,
              avatarTone(person.display_name).text,
            )}
            aria-hidden="true"
          >
            {getInitials(person.display_name)}
          </span>
          <span>{person.display_name}</span>
        </Link>
      ),
    },
    {
      id: 'login',
      header: t('tableLogin'),
      filter: { kind: 'text' },
      cell: (person) => (person.login ? `@${person.login}` : '—'),
    },
    {
      id: 'email',
      header: t('tableEmail'),
      filter: { kind: 'text' },
      cell: (person) => person.email ?? '—',
    },
    {
      id: 'source',
      header: t('sourceLabel'),
      filter: { kind: 'text' },
      cell: (person) => person.primary_source_name,
    },
    {
      id: 'status',
      header: t('tableStatus'),
      required: true,
      filter: {
        kind: 'select',
        options: [
          { value: 'active', label: t('peopleActive') },
          { value: 'disabled', label: t('peopleDisabledInSource') },
          { value: 'retired', label: t('retired') },
        ],
      },
      cell: (person) => <PersonStatusPill person={person} t={t} />,
    },
    {
      id: 'actions',
      header: t('tableActions'),
      required: true,
      className: 'w-px whitespace-nowrap text-right',
      cell: (person) => (
        <RowActionBar
          menuLabel={t('entityActions', { name: person.display_name })}
          inline={[
            {
              id: 'open',
              label: t('personCardTitle'),
              icon: <ArrowUpRight />,
              link: <Link to="/people/$id" params={{ id: person.id }} />,
            },
            ...(onGrant && !person.retired_at && !person.disabled
              ? [
                  {
                    id: 'grant',
                    label: t('grantAccess'),
                    ariaLabel: `${t('grantAccess')}: ${person.display_name}`,
                    icon: <KeyRound />,
                    onSelect: () => {
                      onGrant(person);
                    },
                  },
                ]
              : []),
            ...(history
              ? [
                  {
                    id: 'history',
                    label: t('accessHistory'),
                    icon: <History />,
                    link: (
                      <Link to="/people/$id" params={{ id: person.id }} hash="person-history" />
                    ),
                  },
                ]
              : []),
          ]}
        />
      ),
    },
  ];
}

/** The retired badge wins over the source-side disabled flag; active is the fallback. */
function PersonStatusPill({
  person,
  t,
}: Readonly<{ person: PersonSummary; t: ReturnType<typeof useText> }>) {
  if (person.retired_at)
    return (
      <Pill tone="unknown">{t('peopleRetired', { date: formatDate(person.retired_at) })}</Pill>
    );
  if (person.disabled) return <Pill tone="danger">{t('peopleDisabledInSource')}</Pill>;
  return <Pill tone="ok">{t('peopleActive')}</Pill>;
}

function PeopleListPanel({
  peopleRows,
  term,
  onTermChange,
  onClearQuery,
  onClearStatus,
  onClearSource,
  q,
  status,
  source,
  sourceName,
  t,
}: Readonly<{
  peopleRows: ReactNode;
  term: string;
  onTermChange: (value: string) => void;
  onClearQuery: () => void;
  onClearStatus: () => void;
  onClearSource: () => void;
  q: string | undefined;
  status: PersonStatusFilter | undefined;
  source: string | undefined;
  sourceName: string | undefined;
  t: ReturnType<typeof useText>;
}>) {
  return (
    <Panel>
      <PanelHeader
        actions={
          <div className="flex w-full flex-col gap-2.5">
            <div className="flex w-full flex-wrap items-center gap-2">
              <div className="relative min-w-0 flex-1 basis-64">
                <Search
                  className="pointer-events-none absolute left-2.5 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
                  aria-hidden="true"
                />
                <Input
                  value={term}
                  onChange={(event) => {
                    onTermChange(event.target.value);
                  }}
                  placeholder={t('peopleSearchPlaceholder')}
                  aria-label={t('peopleSearchAria')}
                  className="h-9 pl-8 pr-8"
                />
                {term ? (
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    aria-label={t('clearSearch')}
                    className="absolute right-1 top-1/2 size-7 -translate-y-1/2 p-0 text-muted-foreground hover:text-foreground"
                    onClick={onClearQuery}
                  >
                    <X className="size-3.5" aria-hidden="true" />
                  </Button>
                ) : null}
              </div>
            </div>

            <PeopleFilterChips
              q={q}
              status={status}
              source={source}
              sourceName={sourceName}
              onClearQuery={onClearQuery}
              onClearStatus={onClearStatus}
              onClearSource={onClearSource}
              t={t}
            />
          </div>
        }
      />
      {sourceName ? (
        <p className="mb-3 text-xs text-muted-foreground">
          {t('peopleSourceFilterHint', { name: sourceName })}
        </p>
      ) : null}
      {peopleRows}
    </Panel>
  );
}

function PeopleFilterChips({
  q,
  status,
  source,
  sourceName,
  onClearQuery,
  onClearStatus,
  onClearSource,
  t,
}: Readonly<{
  q: string | undefined;
  status: PersonStatusFilter | undefined;
  source: string | undefined;
  sourceName: string | undefined;
  onClearQuery: () => void;
  onClearStatus: () => void;
  onClearSource: () => void;
  t: ReturnType<typeof useText>;
}>) {
  if (!q && !status && !source) return null;
  return (
    <div className="flex flex-wrap items-center gap-1.5 pt-0.5 text-xs">
      <span className="text-muted-foreground">{t('activeFilters')}:</span>
      {q ? (
        <Button
          variant="secondary"
          size="sm"
          className="h-6 gap-1 rounded-full px-2 text-xs"
          onClick={onClearQuery}
          aria-label={`${t('clearFilter')}: ${t('filterQuery')}`}
        >
          <span>
            {t('filterQuery')}: &laquo;{q}&raquo;
          </span>
          <X className="size-3" aria-hidden="true" />
        </Button>
      ) : null}
      {status ? (
        <Button
          variant="secondary"
          size="sm"
          className="h-6 gap-1 rounded-full px-2 text-xs"
          onClick={onClearStatus}
          aria-label={`${t('clearFilter')}: ${t('filterStatus')}`}
        >
          <span>
            {t('filterStatus')}: {statusLabel(status, t)}
          </span>
          <X className="size-3" aria-hidden="true" />
        </Button>
      ) : null}
      {source ? (
        <Button
          variant="secondary"
          size="sm"
          className="h-6 gap-1 rounded-full px-2 text-xs"
          onClick={onClearSource}
          aria-label={`${t('clearFilter')}: ${t('filterSource')}`}
        >
          <span>
            {t('filterSource')}: {sourceName ?? source}
          </span>
          <X className="size-3" aria-hidden="true" />
        </Button>
      ) : null}
    </div>
  );
}

function peopleQueryParams({
  q,
  source,
  status,
  filters,
  page,
  pageSize,
}: Readonly<{
  q: string | undefined;
  source: string | undefined;
  status: PersonStatusFilter | undefined;
  filters: string | undefined;
  page: number;
  pageSize: number;
}>) {
  return {
    ...(q ? { q } : {}),
    ...(source ? { source_id: source } : {}),
    ...(status ? { status } : {}),
    ...(filters ? { filters } : {}),
    limit: pageSize,
    offset: (page - 1) * pageSize,
  };
}

function PeoplePage() {
  const t = useText();
  const title = useSectionTitle('/people');
  const search = Route.useSearch();
  const navigate = useNavigate({ from: Route.fullPath });
  const { can } = useSession();
  const [term, setTerm] = useState(search.q ?? '');
  const [prevSearchQ, setPrevSearchQ] = useState(search.q);
  if (search.q !== prevSearchQ) {
    setPrevSearchQ(search.q);
    setTerm(search.q ?? '');
  }
  const [createOpen, setCreateOpen] = useState(false);
  const [grantPeople, setGrantPeople] = useState<PersonSummary[] | null>(null);
  const selectSource = (source: string | undefined) => {
    void navigate({ search: { ...search, source, page: undefined } });
  };
  const selectStatus = (status: PersonStatusFilter | undefined) => {
    void navigate({ search: { ...search, status, page: undefined } });
  };
  useEffect(() => {
    const timer = setTimeout(() => {
      if ((search.q ?? '') !== term.trim()) {
        void navigate({ search: { ...search, q: term.trim() || undefined, page: undefined } });
      }
    }, 300);
    return () => {
      clearTimeout(timer);
    };
  }, [term, search, navigate]);

  const page = search.page ?? 1;
  const pageSize = search.pageSize ?? DEFAULT_PAGE_SIZE;
  const filters = search.filters;
  const view = search.view ?? 'list';
  const sources = useQuery({
    queryKey: ['sources'],
    queryFn: api.listSources,
    enabled: can('sources.manage'),
    retry: false,
  });
  const filterSource = sources.data?.find((source) => source.id === search.source);
  const people = useQuery({
    queryKey: [
      'people',
      { q: search.q, source: search.source, status: search.status, page, pageSize, filters },
    ],
    queryFn: () =>
      api.listPeople(
        peopleQueryParams({
          q: search.q,
          source: search.source,
          status: search.status,
          filters,
          page,
          pageSize,
        }),
      ),
    enabled: can('people.read') && view === 'list',
    retry: false,
    placeholderData: keepPreviousData,
  });
  const mayGrant =
    can('runs.start') && can('access.manage') && can('access.read') && !people.isFetching;
  const columns = buildPeopleColumns({
    t,
    history: can('access.read'),
    onGrant: mayGrant
      ? (person) => {
          setGrantPeople([person]);
        }
      : undefined,
  });
  const clearQuery = () => {
    setTerm('');
    void navigate({ search: { ...search, q: undefined, page: undefined } });
  };
  const clearStatus = () => {
    selectStatus(undefined);
  };
  const clearSource = () => {
    selectSource(undefined);
  };

  if (!can('people.read'))
    return (
      <AppShell title={title}>
        <NoPermission permission="people.read" />
      </AppShell>
    );
  let peopleRows: ReactNode;
  if (people.isPending) {
    peopleRows = <SkeletonRows rows={8} />;
  } else if (people.error) {
    peopleRows = <ErrorState error={people.error} onRetry={people.refetch} />;
  } else {
    peopleRows = (
      <DataTable
        id="people.directory"
        label={t('tablePeople')}
        data={people.data.items}
        rowKey={(person) => person.id}
        rowLabel={(person) => person.display_name}
        selection={
          mayGrant
            ? {
                scope: JSON.stringify([
                  view,
                  page,
                  pageSize,
                  search.q,
                  search.source,
                  search.status,
                  filters,
                ]),
                eligible: (person) => !person.retired_at && !person.disabled,
                label: (person) => person.display_name,
                actions: (rows, clear) => (
                  <Button
                    onClick={() => {
                      setGrantPeople(rows);
                      clear();
                    }}
                  >
                    {t('grantAccess')}
                  </Button>
                ),
              }
            : undefined
        }
        emptyState={<EmptyState title={t('peopleEmptyTitle')} hint={t('peopleEmptyHint')} />}
        {...serverColumnFilters(search, navigate)}
        pagination={{
          page,
          pageSize,
          total: people.data.total,
          disabled: people.isFetching,
          onPageChange: (next) =>
            navigate({ search: { ...search, page: next === 1 ? undefined : next } }),
          onPageSizeChange: (size) => {
            void navigate({
              search: {
                ...search,
                pageSize: size === DEFAULT_PAGE_SIZE ? undefined : size,
                page: undefined,
              },
            });
          },
        }}
        columns={columns}
      />
    );
  }

  return (
    <AppShell
      title={title}
      actions={
        can('people.create') ? (
          <Button
            variant="default"
            onClick={() => {
              setCreateOpen(true);
            }}
          >
            <Plus className="size-3.5" /> {t('peopleAddAction')}
          </Button>
        ) : null
      }
    >
      <ListTabs
        value={view}
        items={[
          { value: 'list', label: t('peopleViewList') },
          { value: 'requests', label: t('peopleViewRequests') },
        ]}
        onChange={(next) => {
          void navigate({
            search: {
              ...search,
              view: next === 'requests' ? 'requests' : undefined,
              page: undefined,
              state: undefined,
              filters: undefined,
            },
          });
        }}
      />
      {view === 'requests' ? (
        <PersonRequests
          state={search.state}
          page={page}
          pageSize={pageSize}
          filters={search.filters}
          onNavigate={(next) => {
            void navigate({ search: { ...search, ...next } });
          }}
        />
      ) : (
        <PeopleListPanel
          peopleRows={peopleRows}
          term={term}
          onTermChange={setTerm}
          onClearQuery={clearQuery}
          onClearStatus={clearStatus}
          onClearSource={clearSource}
          q={search.q}
          status={search.status}
          source={search.source}
          sourceName={filterSource?.name}
          t={t}
        />
      )}

      {can('people.create') && createOpen ? (
        <CreatePersonDialog
          sources={sources.data ?? []}
          sourcesError={sources.error}
          sourcesPending={sources.isPending && can('sources.manage')}
          sourcesAllowed={can('sources.manage')}
          onRetrySources={() => {
            void sources.refetch();
          }}
          open={createOpen}
          onOpenChange={setCreateOpen}
        />
      ) : null}
      {grantPeople && (
        <PeopleBulkGrantDialog
          people={grantPeople}
          onClose={() => {
            setGrantPeople(null);
          }}
        />
      )}
    </AppShell>
  );
}
