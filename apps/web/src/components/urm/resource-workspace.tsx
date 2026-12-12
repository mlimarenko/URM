import { useState, type Dispatch, type ReactNode, type SetStateAction } from 'react';
import { useQuery } from '@tanstack/react-query';
import { ChevronLeft, ChevronRight } from 'lucide-react';
import {
  api,
  ApiError,
  type Permission,
  type ResourceAttributeSpec,
  type ResourceErrorCode,
  type ResourceFreshness,
  type ResourceObject,
  type ResourceRef,
  type ResourceTypeSpec,
  type Source,
} from '@/api';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { FilterSelect, ListTabs } from './list-controls';
import { DataTable } from './data-table';
import { Panel, Mono } from './primitives';
import { EmptyState, ErrorState, NoPermission, SkeletonRows } from './states';
import { useText, type MessageKey } from '@/i18n/messages';
import { formatDateTime } from '@/lib/format';
import {
  useResourcePage,
  useResourceSelection,
  type ResourceSelection,
} from './resource-selection';
import { sameRef } from '@/lib/resource-identity';
import { ProcessLaunchPicker } from './process-launch-picker';
import type { LaunchContext } from './process-launch-dialog';
import { useSession } from '@/hooks/use-session';
import {
  ResourceOperationEditor,
  type ResourceOperationTarget,
  type SavedResourceOperation,
} from './resource-operation-editor';
import { ResourceGrantsPanel } from './resource-grants';

interface OperationNavigation {
  onSaved?: ((saved: SavedResourceOperation) => void) | undefined;
}

function ticketError(code: ResourceErrorCode = 'invalid_provider_response'): Error {
  return new ApiError(code === 'permission_denied' ? 403 : 500, '', code);
}

const errorMessages: Record<ResourceErrorCode, MessageKey> = {
  unsupported: 'resourceErrorUnsupported',
  invalid_request: 'resourceErrorInvalidRequest',
  invalid_cursor: 'resourceErrorInvalidCursor',
  not_found: 'resourceErrorNotFound',
  permission_denied: 'noPermission',
  unavailable: 'resourceErrorUnavailable',
  timeout: 'resourceErrorTimeout',
  invalid_provider_response: 'resourceErrorInvalidResponse',
  identity_mismatch: 'resourceErrorIdentity',
  conflict: 'resourceErrorOther',
  invalid_secret: 'resourceErrorOther',
  effect_unknown: 'resourceErrorOther',
};

function readErrorAction(
  t: Text,
  code: ResourceErrorCode,
  retry: () => unknown,
  resetCursor: (() => void) | undefined,
): ReactNode {
  if (code === 'invalid_cursor' && resetCursor) {
    return (
      <Button variant="outline" size="sm" onClick={resetCursor}>
        {t('resourceFirstPage')}
      </Button>
    );
  }
  if (code === 'unsupported') return undefined;
  return (
    <Button
      variant="outline"
      size="sm"
      onClick={() => {
        void retry();
      }}
    >
      {t('retry')}
    </Button>
  );
}

function Freshness({ freshness }: Readonly<{ freshness: ResourceFreshness }>) {
  const t = useText();
  return (
    <p className="text-xs text-muted-foreground">
      {t('resourceFreshness', {
        origin: t(freshness.origin === 'live' ? 'resourceLive' : 'resourceSnapshot'),
        date: formatDateTime(freshness.observed_at),
      })}
    </p>
  );
}

function ReadError({
  error,
  retry,
  resetCursor,
}: Readonly<{ error: unknown; retry: () => unknown; resetCursor?: () => void }>) {
  const t = useText();
  if (error instanceof ApiError && (error.status === 403 || error.code === 'permission_denied'))
    return <NoPermission permission="" />;
  if (error instanceof ApiError && error.code) {
    const code = error.code;
    return (
      <EmptyState
        title={t(errorMessages[code])}
        action={readErrorAction(t, code, retry, resetCursor)}
      />
    );
  }
  return <ErrorState error={error} onRetry={retry} />;
}

type Text = ReturnType<typeof useText>;

/** One attribute value as the detail panel shows it: redacted, secret, missing or literal. */
function attributeText(t: Text, attribute: ResourceAttributeSpec, object: ResourceObject): string {
  const hidden =
    attribute.visibility !== 'public' || object.redacted_fields.includes(attribute.name);
  if (hidden)
    return attribute.visibility === 'secret' ? t('resourceSecret') : t('resourceRedacted');
  const value = object.attributes[attribute.name];
  if (object.unavailable_fields.includes(attribute.name) || value === undefined)
    return t('resourceUnavailable');
  return typeof value === 'string' ? value : JSON.stringify(value);
}

/** A row value in the live list: unknown, unavailable and redacted fields read as a dash. */
function rowAttributeText(
  item: Readonly<{
    redacted_fields: readonly string[];
    unavailable_fields: readonly string[];
    attributes: Readonly<Record<string, unknown>>;
  }>,
  name: string,
): string {
  if (item.redacted_fields.includes(name) || item.unavailable_fields.includes(name)) return '—';
  const value = item.attributes[name];
  if (value === undefined) return '—';
  return typeof value === 'string' ? value : JSON.stringify(value);
}

function objectOperationAvailable(
  type: ResourceTypeSpec,
  object: ResourceObject,
  can: (permission: Permission) => boolean,
): boolean {
  return type.operations.some(
    (operation) =>
      operation.target === 'object' &&
      operation.managed_by === 'resource' &&
      operation.effect !== 'access' &&
      object.supported_operations.includes(operation.name) &&
      can(operation.permission as Permission),
  );
}

function hasCreateOperation(
  type: ResourceTypeSpec,
  can: (permission: Permission) => boolean,
): boolean {
  return type.operations.some(
    (item) =>
      item.target === 'collection' &&
      item.effect === 'create' &&
      item.managed_by === 'resource' &&
      item.guarantee !== 'access_owner' &&
      can(item.permission as Permission),
  );
}

function hasManagedOperation(
  type: ResourceTypeSpec,
  can: (permission: Permission) => boolean,
): boolean {
  return type.operations.some(
    (item) =>
      item.managed_by === 'resource' &&
      item.effect !== 'access' &&
      can(item.permission as Permission),
  );
}

function hasObjectSelectionOperation(
  type: ResourceTypeSpec,
  can: (permission: Permission) => boolean,
): boolean {
  return type.operations.some(
    (item) =>
      item.target === 'object' &&
      item.managed_by === 'resource' &&
      item.effect !== 'access' &&
      can(item.permission as Permission),
  );
}

async function readDetail(
  source: Source,
  type: ResourceTypeSpec,
  refValue: ResourceRef | null,
  signal: AbortSignal,
) {
  if (!refValue) throw ticketError('invalid_request');
  const ticket = await api.readResource(source.name, { kind: 'get', ref: refValue }, signal);
  if (ticket.status !== 'succeeded') throw ticketError(ticket.error?.code);
  if (!ticket.result || !('ref' in ticket.result)) throw ticketError('invalid_provider_response');
  if (!sameRef(ticket.result.ref, refValue)) throw ticketError('identity_mismatch');
  const object = ticket.result;
  const allowed = new Set(
    type.attributes
      .filter(
        (attribute) =>
          attribute.visibility === 'public' &&
          !object.redacted_fields.includes(attribute.name) &&
          !object.unavailable_fields.includes(attribute.name),
      )
      .map((attribute) => attribute.name),
  );
  return {
    object: {
      ...object,
      attributes: Object.fromEntries(
        Object.entries(object.attributes).filter(([name]) => allowed.has(name)),
      ),
    },
    observation_id: ticket.id,
  };
}

/** Row identity: selection checkbox plus the external id that opens the detail panel. */
function identityCell(t: Text, selection: ResourceSelection, onOpen: (ref: ResourceRef) => void) {
  return (
    item: Readonly<{ ref: ResourceRef }> &
      Readonly<{
        redacted_fields: readonly string[];
        unavailable_fields: readonly string[];
        attributes: Readonly<Record<string, unknown>>;
      }>,
  ): ReactNode => (
    <div className="flex items-center gap-3">
      <Checkbox
        aria-label={t('resourceSelect', { name: item.ref.external_id })}
        checked={selection.refs.some((ref) => sameRef(ref, item.ref))}
        onCheckedChange={() => {
          selection.toggle(item.ref);
        }}
      />
      <button
        type="button"
        className="min-w-0 rounded-sm text-left text-sm text-foreground underline [overflow-wrap:anywhere] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
        onClick={() => {
          onOpen({ ...item.ref });
        }}
      >
        {item.ref.external_id}
      </button>
    </div>
  );
}

/** Collection-level operations exist only for a manager with the matching permission. */
function CollectionActions({
  type,
  can,
  selection,
  onOpen,
}: Readonly<{
  type: ResourceTypeSpec;
  can: (permission: Permission) => boolean;
  selection: ResourceSelection;
  onOpen: (target: ResourceOperationTarget) => void;
}>) {
  const t = useText();
  return (
    <div className="flex flex-wrap gap-2">
      {hasCreateOperation(type, can) ? (
        <>
          <Button
            size="sm"
            variant="outline"
            onClick={() => {
              onOpen({ kind: 'collection' });
            }}
          >
            {t('resourceOperationCreate')}
          </Button>
          <Button
            size="sm"
            variant="outline"
            onClick={() => {
              onOpen({ kind: 'collection-batch' });
            }}
          >
            {t('resourceOperationCreateSeveral')}
          </Button>
        </>
      ) : null}
      {hasObjectSelectionOperation(type, can) ? (
        <Button
          size="sm"
          variant="outline"
          disabled={!selection.refs.length || selection.refs.length > 128}
          onClick={() => {
            onOpen({ kind: 'selection', refs: selection.refs.map((ref) => ({ ...ref })) });
          }}
        >
          {t('resourceOperationBatch')}
        </Button>
      ) : null}
    </div>
  );
}

interface OperationEditorState {
  setOperationTarget: Dispatch<SetStateAction<ResourceOperationTarget | null>>;
  operationEditor: ReactNode;
}

function useOperationEditor(
  source: Source,
  type: ResourceTypeSpec,
  types: ResourceTypeSpec[],
  onSaved: OperationNavigation['onSaved'],
): OperationEditorState {
  const [target, setOperationTarget] = useState<ResourceOperationTarget | null>(null);
  const operationEditor = target ? (
    <ResourceOperationEditor
      source={source}
      type={type}
      declaredTypes={types}
      onSaved={onSaved}
      target={target}
      onClose={() => {
        setOperationTarget(null);
      }}
    />
  ) : null;
  return { setOperationTarget, operationEditor };
}

function Detail({
  source,
  type,
  types,
  refValue,
  onSaved,
}: Readonly<
  {
    source: Source;
    type: ResourceTypeSpec;
    types: ResourceTypeSpec[];
    refValue: ResourceRef | null;
  } & OperationNavigation
>) {
  const t = useText();
  const { can } = useSession();
  const [launchContext, setLaunchContext] = useState<LaunchContext | null>(null);
  const { setOperationTarget, operationEditor } = useOperationEditor(source, type, types, onSaved);
  const query = useQuery({
    queryKey: ['resource', 'get', source.id, type.name, refValue?.external_id],
    enabled: Boolean(refValue && type.read.get),
    retry: false,
    retryOnMount: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    queryFn: ({ signal }) => readDetail(source, type, refValue, signal),
  });
  const object = query.data?.object;
  let body: ReactNode;
  if (!refValue) {
    body = <EmptyState title={t('resourceChoose')} />;
  } else if (!type.read.get) {
    body = <EmptyState title={t('resourcesUnsupported')} />;
  } else if (query.isPending) {
    body = <SkeletonRows rows={3} />;
  } else if (query.error) {
    body = <ReadError error={query.error} retry={query.refetch} />;
  } else if (!object) {
    body = null;
  } else {
    body = (
      <>
        <div className="break-all text-sm">{object.ref.external_id}</div>
        <Freshness freshness={object.freshness} />
        {can('sources.manage') && objectOperationAvailable(type, object, can) ? (
          <Button
            size="sm"
            variant="outline"
            className="self-start"
            onClick={() => {
              setOperationTarget({
                kind: 'object',
                observation: {
                  object,
                  observation_id: query.data.observation_id,
                },
              });
            }}
          >
            {t('resourceOperationOpen')}
          </Button>
        ) : null}
        {can('runs.start') && can('sources.manage') && object.freshness.origin === 'live' ? (
          <Button
            variant="outline"
            size="sm"
            className="self-start"
            onClick={() => {
              setLaunchContext({
                kind: 'resource',
                ref: { ...object.ref },
                observation_id: query.data.observation_id,
                label: object.ref.external_id,
              });
            }}
          >
            {t('resourceLaunchProcess')}
          </Button>
        ) : null}
        <Button
          variant="outline"
          size="sm"
          className="self-start"
          disabled={query.isFetching}
          onClick={() => void query.refetch()}
        >
          {t('resourceRefresh')}
        </Button>
        <dl className="flex min-w-0 flex-col gap-3">
          {type.attributes.map((attribute) => (
            <div key={attribute.name} className="min-w-0">
              <dt className="text-xs text-muted-foreground">{attribute.title}</dt>
              <dd className="break-words [overflow-wrap:anywhere] text-sm">
                {attributeText(t, attribute, object)}
              </dd>
            </div>
          ))}
        </dl>
      </>
    );
  }
  return (
    <Panel>
      <div className="flex flex-col gap-3 p-4 min-w-0">
        <h2 className="font-medium">{t('resourceDetails')}</h2>
        {body}
      </div>
      {launchContext ? (
        <ProcessLaunchPicker
          open
          context={launchContext}
          onOpenChange={(open) => {
            if (!open) setLaunchContext(null);
          }}
        />
      ) : null}
      {operationEditor}
    </Panel>
  );
}

function TypeWorkspace({
  source,
  type,
  types,
  renderSelection,
  onSaved,
}: Readonly<
  {
    source: Source;
    type: ResourceTypeSpec;
    types: ResourceTypeSpec[];
    renderSelection?: (selection: ResourceSelection) => ReactNode;
  } & OperationNavigation
>) {
  const t = useText();
  const { can } = useSession();
  const [draft, setDraft] = useState('');
  const [search, setSearch] = useState('');
  const [cursors, setCursors] = useState<(string | null)[]>([null]);
  const [active, setActive] = useState<ResourceRef | null>(null);
  const selection = useResourceSelection();
  const { setOperationTarget, operationEditor } = useOperationEditor(source, type, types, onSaved);
  const cursor = cursors.at(-1) ?? null;
  const query = useResourcePage(source, type, search, cursor);
  let listBody: ReactNode;
  if (!type.read.list) {
    listBody = <EmptyState title={t('resourcesUnsupported')} />;
  } else if (query.isPending) {
    listBody = <SkeletonRows rows={4} />;
  } else if (query.error) {
    listBody = (
      <ReadError
        error={query.error}
        retry={query.refetch}
        resetCursor={() => {
          setCursors([null]);
          if (cursor === null) void query.refetch();
        }}
      />
    );
  } else {
    const page = query.data;
    listBody = (
      <>
        <Freshness freshness={page.freshness} />
        {page.items.length === 0 ? (
          <EmptyState title={t('resourceEmpty')} />
        ) : (
          <DataTable
            id={`live-resources-${source.id}-${type.name}`}
            label={type.title}
            data={page.items}
            rowKey={(item) => item.ref.external_id}
            pagination={false}
            columns={[
              {
                id: 'identity',
                header: type.title,
                cell: identityCell(t, selection, setActive),
              },
              ...type.attributes
                .filter((attribute) => attribute.visibility === 'public')
                .map((attribute) => ({
                  id: attribute.name,
                  header: attribute.title,
                  cell: (item: (typeof page.items)[number]) =>
                    rowAttributeText(item, attribute.name),
                })),
            ]}
          />
        )}
        <nav
          data-slot="cursor-pagination"
          aria-label={t('listPages')}
          className="flex flex-wrap items-center justify-between gap-3 border-t border-border pt-3 text-sm text-muted-foreground"
        >
          <Mono>
            {t('pageShort')} {cursors.length}
          </Mono>
          <div className="flex flex-wrap items-center gap-1">
            <Button
              variant="outline"
              size="sm"
              className="h-11 min-w-11 px-2.5 sm:h-8 sm:min-w-8"
              disabled={cursors.length <= 1}
              onClick={() => {
                setCursors((previous) => previous.slice(0, -1));
              }}
            >
              <ChevronLeft className="size-4" aria-hidden="true" />
              <span className="hidden sm:inline">{t('previous')}</span>
            </Button>
            <Button
              variant="outline"
              size="sm"
              className="h-11 min-w-11 px-2.5 sm:h-8 sm:min-w-8"
              disabled={!page.next_cursor}
              onClick={() => {
                if (page.next_cursor) setCursors((previous) => [...previous, page.next_cursor]);
              }}
            >
              <span className="hidden sm:inline">{t('next')}</span>
              <ChevronRight className="size-4" aria-hidden="true" />
            </Button>
          </div>
        </nav>
      </>
    );
  }
  return (
    <div className="grid min-w-0 gap-4 lg:grid-cols-2">
      <Panel>
        <div className="flex min-w-0 flex-col gap-3 p-4">
          {type.read.search ? (
            <form
              className="flex gap-2"
              onSubmit={(event) => {
                event.preventDefault();
                setSearch(draft);
                setCursors([null]);
              }}
            >
              <Input
                aria-label={t('resourceSearch')}
                value={draft}
                onChange={(event) => {
                  setDraft(event.target.value);
                }}
              />
              <Button type="submit">{t('resourceSearch')}</Button>
            </form>
          ) : null}
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-sm">
              {t('resourceSelected', { count: selection.refs.length })}
            </span>
            <Button
              variant="ghost"
              size="sm"
              disabled={!selection.refs.length}
              onClick={selection.clear}
            >
              {t('resourceClear')}
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={!type.read.list || query.isFetching}
              onClick={() => void query.refetch()}
            >
              {t('resourceRefresh')}
            </Button>
          </div>
          {renderSelection?.(selection)}
          {can('sources.manage') && hasManagedOperation(type, can) ? (
            <CollectionActions
              type={type}
              can={can}
              selection={selection}
              onOpen={setOperationTarget}
            />
          ) : null}
          {listBody}
        </div>
      </Panel>
      <Detail source={source} type={type} types={types} refValue={active} onSaved={onSaved} />
      {operationEditor}
    </div>
  );
}

export function ResourceWorkspace({
  source,
  types,
  renderSelection,
  onSaved,
}: Readonly<
  {
    source: Source;
    types: ResourceTypeSpec[];
    renderSelection?: (selection: ResourceSelection) => ReactNode;
  } & OperationNavigation
>) {
  return (
    <SourceWorkspace
      key={source.id}
      source={source}
      types={types}
      onSaved={onSaved}
      {...(renderSelection ? { renderSelection } : {})}
    />
  );
}

function SourceWorkspace({
  source,
  types,
  renderSelection,
  onSaved,
}: Readonly<
  {
    source: Source;
    types: ResourceTypeSpec[];
    renderSelection?: (selection: ResourceSelection) => ReactNode;
  } & OperationNavigation
>) {
  const t = useText();
  const { can } = useSession();
  const [view, setView] = useState<'resources' | 'grants'>('resources');
  const [typeName, setTypeName] = useState(types[0]?.name ?? '');
  const type = types.find((item) => item.name === typeName);
  const grants = can('settings.manage');
  let content: ReactNode;
  if (view === 'grants' && grants) {
    content = <ResourceGrantsPanel source={source} types={types} />;
  } else if (!type) {
    content = <EmptyState title={t('resourcesUnsupported')} />;
  } else {
    content = (
      <>
        <FilterSelect
          label={t('resourceType')}
          value={typeName}
          onChange={setTypeName}
          options={types.map((item) => ({ value: item.name, label: item.title }))}
        />
        <TypeWorkspace
          key={`${source.id}:${type.name}`}
          source={source}
          type={type}
          types={types}
          onSaved={onSaved}
          {...(renderSelection ? { renderSelection } : {})}
        />
      </>
    );
  }
  return (
    <div className="flex min-w-0 flex-col gap-4">
      {grants ? (
        <ListTabs
          value={view}
          onChange={setView}
          ariaLabel={t('resourceGrantsTitle')}
          items={[
            { value: 'resources', label: t('resourceTabResources') },
            { value: 'grants', label: t('resourceTabGrants') },
          ]}
        />
      ) : null}
      {content}
    </div>
  );
}
