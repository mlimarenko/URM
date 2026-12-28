import { Pencil, Trash2 } from 'lucide-react';
import { RowActionBar } from './row-actions';
import { useMemo, useState, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import {
  api,
  ApiError,
  type GrantTarget,
  type ResourceOperationGrant,
  type ResourceRef,
  type ResourceTypeSpec,
  type Source,
} from '@/api';
import { ResourceReferenceField } from '@/components/forms/resource-reference-field';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { useSession } from '@/hooks/use-session';
import { useText, type MessageKey } from '@/i18n/messages';
import { isResourceRef } from '@/lib/resource-identity';
import { ConfirmDangerous } from './confirm-dangerous';
import { FilterSelect } from './list-controls';
import { DataTable } from './data-table';
import { Panel, Pill } from './primitives';
import { PrincipalPicker, type PrincipalPickerLabels } from './principal-picker';
import { usePrincipalNames, type PrincipalLoader } from '@/hooks/use-principal-names';
import {
  destinationGrant,
  destinationGrantChoices,
  grantKey,
  grantSelector,
  targetGrant,
  targetGrantChoices,
  type DestinationGrantChoice,
  type TargetGrantChoice,
} from './resource-grant-model';
import { EmptyState, ErrorState, NoPermission, SkeletonRows } from './states';

const loadPrincipals: PrincipalLoader = (query, signal) => api.listPrincipalOptions(query, signal);

function principalLabels(t: ReturnType<typeof useText>): PrincipalPickerLabels {
  return {
    label: t('resourceGrantPrincipal'),
    search: t('resourceGrantPrincipalSearch'),
    selected: t('resourceGrantPrincipalSelected'),
    empty: t('resourceGrantPrincipalEmpty'),
    unavailable: t('resourceGrantPrincipalUnavailable'),
    shown: (shown, total) => t('resourceGrantShown', { shown, total }),
    remove: (name) => t('resourceGrantPrincipalRemove', { name }),
  };
}

function typeTitle(types: ResourceTypeSpec[], name: string): string {
  return types.find((type) => type.name === name)?.title ?? name;
}

function scopeLabel(scope: ResourceOperationGrant['scope']): MessageKey {
  return scope === 'destination' ? 'resourceGrantScopeDestination' : 'resourceGrantScopeTarget';
}

function targetLabel(target: GrantTarget): MessageKey {
  return target === 'collection' ? 'resourceGrantTargetCollection' : 'resourceGrantTargetObject';
}

function isReferenceCollection(grant: ResourceOperationGrant): boolean {
  return (
    grant.scope === 'target' &&
    grant.target === 'collection' &&
    grant.operation.startsWith('access.')
  );
}

function collectionLabel(grant: ResourceOperationGrant): MessageKey {
  return isReferenceCollection(grant) ? 'resourceGrantReferenceAll' : 'resourceGrantCollection';
}

type Text = ReturnType<typeof useText>;
type GrantChoice = TargetGrantChoice | DestinationGrantChoice;

function scopeCell(t: Text) {
  return (grant: ResourceOperationGrant): ReactNode => (
    <Pill tone={grant.scope === 'destination' ? 'brand' : 'neutral'}>
      {t(scopeLabel(grant.scope))}
    </Pill>
  );
}

function grantActionsCell(
  t: Text,
  onEdit: (grant: ResourceOperationGrant) => void,
  onDelete: (grant: ResourceOperationGrant) => void,
) {
  return (grant: ResourceOperationGrant): ReactNode => (
    <RowActionBar
      menuLabel={t('entityActions', { name: grant.operation })}
      inline={[
        {
          id: 'edit',
          label: t('resourceGrantEdit'),
          icon: <Pencil />,
          onSelect: () => {
            onEdit(grant);
          },
        },
        {
          id: 'delete',
          label: t('resourceGrantDelete'),
          icon: <Trash2 />,
          destructive: true,
          onSelect: () => {
            onDelete(grant);
          },
        },
      ]}
    />
  );
}

function operationChoice(
  targetChoices: readonly TargetGrantChoice[],
  resourceType: string,
  operation: string,
): TargetGrantChoice | undefined {
  return targetChoices.find(
    (entry) => entry.resource_type === resourceType && entry.operation === operation,
  );
}

function draftOperationChoice(
  draft: GrantDraft,
  targetChoices: readonly TargetGrantChoice[],
  operation: string,
): TargetGrantChoice | undefined {
  if (draft.scope !== 'target') return undefined;
  return operationChoice(targetChoices, draft.resourceType, operation);
}

function operationTargetLabel(
  t: Text,
  targetChoices: readonly TargetGrantChoice[],
  resourceType: string,
  operation: string,
): string {
  return t(
    targetLabel(operationChoice(targetChoices, resourceType, operation)?.target ?? 'object'),
  );
}

function targetChoiceFor(
  draft: GrantDraft,
  targetChoices: readonly TargetGrantChoice[],
): TargetGrantChoice | undefined {
  if (draft.scope !== 'target') return undefined;
  return targetChoices.find(
    (choice) =>
      choice.resource_type === draft.resourceType &&
      choice.operation === draft.operation &&
      choice.target === draft.target,
  );
}

function destinationChoiceFor(
  draft: GrantDraft,
  destinationChoices: readonly DestinationGrantChoice[],
): DestinationGrantChoice | undefined {
  if (draft.scope !== 'destination') return undefined;
  return destinationChoices.find(
    (choice) =>
      choice.resource_type === draft.resourceType &&
      choice.operation === draft.operation &&
      choice.containers.includes(draft.containerType),
  );
}

function draftRefsValid(draft: GrantDraft, sourceId: string, refType: string): boolean {
  if (draft.scope === 'target' && draft.target === 'collection')
    return draft.externalRefs.length === 0;
  return (
    draft.externalRefs.length > 0 &&
    draft.externalRefs.every((ref) => ref.source_id === sourceId && ref.resource_type === refType)
  );
}

function draftCanSubmit(
  draft: GrantDraft,
  busy: boolean,
  choice: GrantChoice | undefined,
  refsValid: boolean,
): boolean {
  if (busy || !choice || !draft.principalId) return false;
  if (!refsValid) return false;
  return draft.scope === 'target' || draft.containerType !== '';
}

/** The one wire grant the current draft describes; an incomplete key is refused. */
function grantFromDraft(
  draft: GrantDraft,
  targetChoice: TargetGrantChoice | undefined,
  destinationChoice: DestinationGrantChoice | undefined,
): ResourceOperationGrant {
  if (draft.scope === 'target') {
    if (!targetChoice) throw new Error('invalid_request');
    return targetGrant(
      draft.principalId,
      targetChoice,
      draft.target,
      draft.target === 'object' ? draft.externalRefs.map((ref) => ref.external_id) : [],
      draft.attributes,
    );
  }
  if (!destinationChoice) throw new Error('invalid_request');
  return destinationGrant(
    draft.principalId,
    destinationChoice,
    draft.containerType,
    draft.externalRefs.map((ref) => ref.external_id),
  );
}

function GrantIdentity({
  grant,
  types,
  principalName,
}: Readonly<{
  grant: ResourceOperationGrant;
  types: ResourceTypeSpec[];
  principalName: string;
}>) {
  const t = useText();
  return (
    <dl className="flex min-w-0 flex-col gap-1 text-sm">
      <div>
        <dt className="inline text-muted-foreground">{t('resourceGrantPrincipal')}: </dt>
        <dd className="inline">{principalName}</dd>
      </div>
      <div>
        <dt className="inline text-muted-foreground">{t('resourceGrantScope')}: </dt>
        <dd className="inline">{t(scopeLabel(grant.scope))}</dd>
      </div>
      <div>
        <dt className="inline text-muted-foreground">{t('resourceGrantType')}: </dt>
        <dd className="inline">{typeTitle(types, grant.resource_type)}</dd>
      </div>
      <div>
        <dt className="inline text-muted-foreground">{t('resourceGrantOperation')}: </dt>
        <dd className="inline">{grant.operation}</dd>
      </div>
      {grant.scope === 'destination' ? (
        <div>
          <dt className="inline text-muted-foreground">{t('resourceGrantContainerType')}: </dt>
          <dd className="inline">{typeTitle(types, grant.container_type)}</dd>
        </div>
      ) : null}
      <div>
        <dt className="inline text-muted-foreground">{t('resourceGrantExternalIds')}: </dt>
        <dd className="inline break-words [overflow-wrap:anywhere]">
          {grant.external_ids.length ? grant.external_ids.join(', ') : t(collectionLabel(grant))}
        </dd>
      </div>
      <div>
        <dt className="inline text-muted-foreground">{t('resourceGrantAttributes')}: </dt>
        <dd className="inline">
          {grant.attributes.length ? grant.attributes.join(', ') : t('resourceGrantAttributesNone')}
        </dd>
      </div>
    </dl>
  );
}

interface GrantDraft {
  scope: 'target' | 'destination';
  principalId: string;
  resourceType: string;
  operation: string;
  target: GrantTarget;
  containerType: string;
  externalRefs: ResourceRef[];
  attributes: string[];
}

const emptyDraft: GrantDraft = {
  scope: 'target',
  principalId: '',
  resourceType: '',
  operation: '',
  target: 'object',
  containerType: '',
  externalRefs: [],
  attributes: [],
};

function draftFromGrant(grant: ResourceOperationGrant, sourceId: string): GrantDraft {
  const refType = grant.scope === 'destination' ? grant.container_type : grant.resource_type;
  return {
    scope: grant.scope,
    principalId: grant.principal_id,
    resourceType: grant.resource_type,
    operation: grant.operation,
    target: grant.target,
    containerType: grant.container_type,
    externalRefs: grant.external_ids.map((externalId) => ({
      source_id: sourceId,
      resource_type: refType,
      external_id: externalId,
    })),
    attributes: [...grant.attributes],
  };
}

function GrantsTable({
  pending,
  error,
  onRetry,
  data,
  types,
  sourceId,
  principalName,
  onEdit,
  onDelete,
}: Readonly<{
  pending: boolean;
  error: unknown;
  onRetry: () => unknown;
  data: readonly ResourceOperationGrant[] | undefined;
  types: ResourceTypeSpec[];
  sourceId: string;
  principalName: (id: string) => string;
  onEdit: (grant: ResourceOperationGrant) => void;
  onDelete: (grant: ResourceOperationGrant) => void;
}>) {
  const t = useText();
  if (pending) return <SkeletonRows rows={3} />;
  if (error) return <ErrorState error={error} onRetry={onRetry} />;
  if (!data?.length) return <EmptyState title={t('resourceGrantsEmpty')} />;
  return (
    <DataTable
      id={`resource-grants-${sourceId}`}
      label={t('resourceGrantsTitle')}
      data={data}
      rowKey={grantKey}
      rowLabel={(grant) =>
        `${principalName(grant.principal_id)} · ${grant.resource_type} · ${grant.operation}`
      }
      columns={[
        {
          id: 'principal',
          header: t('resourceGrantPrincipal'),
          getFilterValue: (grant) => principalName(grant.principal_id),
          filter: { kind: 'text' },
          cell: (grant) => principalName(grant.principal_id),
        },
        {
          id: 'scope',
          header: t('resourceGrantScope'),
          getFilterValue: (grant) => grant.scope,
          filter: {
            kind: 'select',
            options: [
              { value: 'target', label: t('resourceGrantScopeTarget') },
              { value: 'destination', label: t('resourceGrantScopeDestination') },
            ],
          },
          cell: scopeCell(t),
        },
        {
          id: 'type',
          header: t('resourceGrantType'),
          getFilterValue: (grant) => typeTitle(types, grant.resource_type),
          filter: { kind: 'select' },
          cell: (grant) => typeTitle(types, grant.resource_type),
        },
        {
          id: 'operation',
          header: t('resourceGrantOperation'),
          getFilterValue: (grant) => grant.operation,
          filter: { kind: 'select' },
          cell: (grant) => grant.operation,
        },
        {
          id: 'target',
          header: t('resourceGrantScopeTarget'),
          getFilterValue: (grant) => grant.target,
          filter: {
            kind: 'select',
            options: [
              { value: 'collection', label: t('resourceGrantTargetCollection') },
              { value: 'object', label: t('resourceGrantTargetObject') },
            ],
          },
          cell: (grant) => t(targetLabel(grant.target)),
        },
        {
          id: 'container',
          header: t('resourceGrantContainerType'),
          getFilterValue: (grant) =>
            grant.scope === 'destination' ? typeTitle(types, grant.container_type) : undefined,
          filter: { kind: 'select' },
          cell: (grant) =>
            grant.scope === 'destination' ? typeTitle(types, grant.container_type) : '—',
        },
        {
          id: 'external-ids',
          header: t('resourceGrantExternalIds'),
          getFilterValue: (grant) =>
            grant.external_ids.length ? grant.external_ids.join(' ') : undefined,
          filter: { kind: 'text' },
          cell: (grant) =>
            grant.external_ids.length ? grant.external_ids.join(', ') : t(collectionLabel(grant)),
        },
        {
          id: 'attributes',
          header: t('resourceGrantAttributes'),
          getFilterValue: (grant) =>
            grant.attributes.length ? grant.attributes.join(' ') : undefined,
          filter: { kind: 'text' },
          cell: (grant) =>
            grant.attributes.length
              ? grant.attributes.join(', ')
              : t('resourceGrantAttributesNone'),
        },
        {
          id: 'actions',
          header: t('settingsActions'),
          required: true,
          cell: grantActionsCell(t, onEdit, onDelete),
        },
      ]}
    />
  );
}

export function ResourceGrantsPanel({
  source,
  types,
}: Readonly<{ source: Source; types: ResourceTypeSpec[] }>) {
  const t = useText();
  const { can } = useSession();
  const grants = useQuery({
    queryKey: ['resource-grants', source.id],
    queryFn: ({ signal }) => api.listResourceGrants(source.name, signal),
    retry: false,
  });
  const [editor, setEditor] = useState<ResourceOperationGrant | 'new' | null>(null);
  const [deleting, setDeleting] = useState<ResourceOperationGrant | null>(null);
  const [deleteError, setDeleteError] = useState<unknown>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);
  const principalIds = useMemo(
    () => [...new Set((grants.data ?? []).map((grant) => grant.principal_id))],
    [grants.data],
  );
  const { names } = usePrincipalNames(principalIds, loadPrincipals, 'settings-principals');
  const principalName = (id: string) => names.get(id) ?? t('resourceGrantPrincipalUnavailable');

  async function removeGrant() {
    if (!deleting) return;
    setDeleteBusy(true);
    setDeleteError(null);
    try {
      await api.deleteResourceGrant(source.name, grantSelector(deleting));
      await grants.refetch();
      setDeleting(null);
    } catch (error) {
      setDeleteError(error);
    } finally {
      setDeleteBusy(false);
    }
  }

  return (
    <Panel ariaLabel={t('resourceGrantsTitle')}>
      <div className="flex min-w-0 flex-col gap-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="flex min-w-0 flex-col gap-1">
            <h2 className="font-medium">{t('resourceGrantsTitle')}</h2>
            <p className="max-w-2xl text-xs text-muted-foreground">{t('resourceGrantsHelp')}</p>
          </div>
          <Button
            size="sm"
            disabled={!can('settings.manage')}
            onClick={() => {
              setEditor('new');
            }}
          >
            {t('resourceGrantsCreate')}
          </Button>
        </div>
        {deleteError ? (
          <p role="alert" className="text-sm text-danger">
            {t('resourceGrantError')}
          </p>
        ) : null}
        <GrantsTable
          pending={grants.isPending}
          error={grants.error}
          onRetry={grants.refetch}
          data={grants.data}
          types={types}
          sourceId={source.id}
          principalName={principalName}
          onEdit={setEditor}
          onDelete={(grant) => {
            setDeleteError(null);
            setDeleting(grant);
          }}
        />
      </div>
      {editor ? (
        <GrantEditorDialog
          key={source.id}
          source={source}
          types={types}
          editing={editor === 'new' ? null : editor}
          principalName={editor === 'new' ? '' : principalName(editor.principal_id)}
          onClose={() => {
            setEditor(null);
          }}
          onSaved={async () => {
            setEditor(null);
            await grants.refetch();
          }}
        />
      ) : null}
      <ConfirmDangerous
        open={Boolean(deleting)}
        onOpenChange={(open) => {
          if (!open) setDeleting(null);
        }}
        title={t('resourceGrantDelete')}
        description={t('resourceGrantDeleteConsequence')}
        confirmWord={t('resourceGrantDeleteWord')}
        confirmLabel={t('resourceGrantDelete')}
        consequences={[t('resourceGrantDeleteConsequence')]}
        extra={
          deleting ? (
            <GrantIdentity
              grant={deleting}
              types={types}
              principalName={principalName(deleting.principal_id)}
            />
          ) : null
        }
        pending={deleteBusy}
        onConfirm={() => void removeGrant()}
      />
    </Panel>
  );
}

/** Scope choice and principal picker; a locked grant key keeps both read-only. */
function GrantScopeFields({
  draft,
  editing,
  onChange,
}: Readonly<{
  draft: GrantDraft;
  editing: boolean;
  onChange: (next: GrantDraft) => void;
}>) {
  const t = useText();
  if (editing) return null;
  return (
    <>
      <FilterSelect
        label={t('resourceGrantScope')}
        value={draft.scope}
        options={[
          { value: 'target', label: t('resourceGrantScopeTarget') },
          { value: 'destination', label: t('resourceGrantScopeDestination') },
        ]}
        onChange={(value) => {
          onChange({
            ...emptyDraft,
            principalId: draft.principalId,
            scope: value === 'destination' ? 'destination' : 'target',
          });
        }}
      />
      <PrincipalPicker
        key={draft.scope}
        value={draft.principalId ? [draft.principalId] : []}
        onChange={(ids) => {
          onChange({ ...draft, principalId: ids[0] ?? '' });
        }}
        load={loadPrincipals}
        namespace="settings-principals"
        labels={principalLabels(t)}
        multiple={false}
        max={1}
      />
    </>
  );
}

function GrantTypeSelect({
  draft,
  types,
  editing,
  onChange,
}: Readonly<{
  draft: GrantDraft;
  types: ResourceTypeSpec[];
  editing: boolean;
  onChange: (resourceType: string) => void;
}>) {
  const t = useText();
  if (editing) return null;
  return (
    <FilterSelect
      label={t('resourceGrantType')}
      value={draft.resourceType}
      options={types.map((type) => ({ value: type.name, label: type.title }))}
      onChange={onChange}
    />
  );
}

function GrantOperationSelect({
  draft,
  typeChoices,
  targetChoices,
  editing,
  onChange,
}: Readonly<{
  draft: GrantDraft;
  typeChoices: readonly GrantChoice[];
  targetChoices: readonly TargetGrantChoice[];
  editing: boolean;
  onChange: (operation: string) => void;
}>) {
  const t = useText();
  if (editing || !draft.resourceType) return null;
  return (
    <FilterSelect
      label={t('resourceGrantOperation')}
      value={draft.operation}
      options={Array.from(new Set(typeChoices.map((entry) => entry.operation))).map(
        (operation) => ({
          value: operation,
          label:
            draft.scope === 'target'
              ? `${operation} · ${operationTargetLabel(t, targetChoices, draft.resourceType, operation)}`
              : operation,
        }),
      )}
      onChange={onChange}
    />
  );
}

function GrantChooseHint({ draft }: Readonly<{ draft: GrantDraft }>) {
  const t = useText();
  if (draft.resourceType && draft.operation) return null;
  return <p className="text-xs text-muted-foreground">{t('resourceGrantChoose')}</p>;
}

function GrantContainerSelect({
  draft,
  destinationChoices,
  types,
  onChange,
}: Readonly<{
  draft: GrantDraft;
  destinationChoices: readonly DestinationGrantChoice[];
  types: ResourceTypeSpec[];
  onChange: (containerType: string) => void;
}>) {
  const t = useText();
  if (draft.scope !== 'destination' || !draft.operation) return null;
  return (
    <FilterSelect
      label={t('resourceGrantContainerType')}
      value={draft.containerType}
      options={
        destinationChoices
          .find(
            (entry) =>
              entry.resource_type === draft.resourceType && entry.operation === draft.operation,
          )
          ?.containers.map((name) => ({ value: name, label: typeTitle(types, name) })) ?? []
      }
      onChange={onChange}
    />
  );
}

/** Reference-collection wording plus the object/collection scope switch. */
function GrantReferenceSection({
  draft,
  source,
  types,
  editing,
  targetChoice,
  onChange,
}: Readonly<{
  draft: GrantDraft;
  source: Source;
  types: ResourceTypeSpec[];
  editing: boolean;
  targetChoice: TargetGrantChoice | undefined;
  onChange: (target: GrantTarget) => void;
}>) {
  const t = useText();
  if (draft.scope !== 'target' || !targetChoice?.reference) return null;
  return (
    <>
      <p className="text-xs text-muted-foreground">
        {t('resourceGrantReferenceContext', {
          source: source.name,
          type: typeTitle(types, draft.resourceType),
          action: draft.operation,
        })}
      </p>
      <p className="text-xs text-muted-foreground">{t('resourceGrantReferenceNote')}</p>
      {editing ? null : (
        <FilterSelect
          label={t('resourceGrantReferenceScope')}
          value={draft.target}
          options={[
            { value: 'object', label: t('resourceGrantReferenceSelected') },
            { value: 'collection', label: t('resourceGrantReferenceAll') },
          ]}
          onChange={(value) => {
            onChange(value === 'collection' ? 'collection' : 'object');
          }}
        />
      )}
    </>
  );
}

function GrantDestinationHelp({ draft }: Readonly<{ draft: GrantDraft }>) {
  const t = useText();
  if (draft.scope !== 'destination') return null;
  return <p className="text-xs text-muted-foreground">{t('resourceGrantDestinationHelp')}</p>;
}

/** External ids: a collection-wide grant states the scope, an object grant takes references. */
function GrantExternalFields({
  draft,
  source,
  types,
  typeChoices,
  targetChoice,
  refType,
  onChange,
}: Readonly<{
  draft: GrantDraft;
  source: Source;
  types: ResourceTypeSpec[];
  typeChoices: readonly GrantChoice[];
  targetChoice: TargetGrantChoice | undefined;
  refType: string;
  onChange: (refs: ResourceRef[]) => void;
}>) {
  const t = useText();
  if (draft.scope === 'target' && draft.target === 'collection') {
    return (
      <p className="text-sm">
        {t(targetChoice?.reference ? 'resourceGrantReferenceAll' : 'resourceGrantCollection')}
      </p>
    );
  }
  if (!draft.resourceType || typeChoices.length === 0) return null;
  if (draft.scope !== 'destination' && draft.target !== 'object') return null;
  return (
    <ResourceReferenceField
      title={t('resourceGrantExternalIds')}
      label={
        draft.scope === 'destination' ? t('resourceGrantParentRef') : t('resourceGrantObjectRef')
      }
      help={null}
      value={draft.externalRefs}
      multiple
      readOnly={false}
      scope={{
        source,
        types: types.filter((type) => type.name === refType && type.read.get),
      }}
      onChange={(value) => {
        onChange(Array.isArray(value) ? value.filter(isResourceRef) : []);
      }}
    />
  );
}

function GrantAttributesSection({
  draft,
  targetChoice,
  attributes,
  onToggle,
}: Readonly<{
  draft: GrantDraft;
  targetChoice: TargetGrantChoice | undefined;
  attributes: readonly string[];
  onToggle: (name: string, checked: boolean) => void;
}>) {
  const t = useText();
  if (draft.scope !== 'target' || !targetChoice) return null;
  if (attributes.length === 0)
    return <p className="text-xs text-muted-foreground">{t('resourceGrantNoAttributes')}</p>;
  return (
    <fieldset className="flex min-w-0 flex-col gap-2 border-0 p-0">
      <legend className="text-sm font-medium">{t('resourceGrantAttributes')}</legend>
      {attributes.map((name) => (
        <label key={name} className="flex items-center gap-2 text-sm">
          <Checkbox
            checked={draft.attributes.includes(name)}
            onCheckedChange={(checked) => {
              onToggle(name, checked === true);
            }}
          />
          {name}
        </label>
      ))}
    </fieldset>
  );
}

function GrantNoChoicesHint({
  draft,
  typeChoices,
  choice,
}: Readonly<{
  draft: GrantDraft;
  typeChoices: readonly GrantChoice[];
  choice: GrantChoice | undefined;
}>) {
  const t = useText();
  if (choice || !draft.resourceType || typeChoices.length !== 0) return null;
  return <p className="text-xs text-muted-foreground">{t('resourceGrantNoChoices')}</p>;
}

function GrantEditorDialog({
  source,
  types,
  editing,
  principalName,
  onClose,
  onSaved,
}: Readonly<{
  source: Source;
  types: ResourceTypeSpec[];
  editing: ResourceOperationGrant | null;
  principalName: string;
  onClose: () => void;
  onSaved: () => Promise<void>;
}>) {
  const t = useText();
  const [draft, setDraft] = useState<GrantDraft>(() =>
    editing ? draftFromGrant(editing, source.id) : emptyDraft,
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const targetChoices = useMemo(() => targetGrantChoices(types), [types]);
  const destinationChoices = useMemo(() => destinationGrantChoices(types), [types]);
  const choices: readonly GrantChoice[] =
    draft.scope === 'target' ? targetChoices : destinationChoices;
  const typeChoices = choices.filter((choice) => choice.resource_type === draft.resourceType);
  const targetChoice = targetChoiceFor(draft, targetChoices);
  const destinationChoice = destinationChoiceFor(draft, destinationChoices);
  const choice: GrantChoice | undefined =
    draft.scope === 'target' ? targetChoice : destinationChoice;
  const attributes = targetChoice?.attributes ?? [];
  const refType = draft.scope === 'destination' ? draft.containerType : draft.resourceType;
  const refsValid = draftRefsValid(draft, source.id, refType);
  const canSubmit = draftCanSubmit(draft, busy, choice, refsValid);

  const update = (next: Partial<GrantDraft>) => {
    setDraft((previous) => ({ ...previous, ...next }));
    setError(null);
  };
  const chooseType = (resourceType: string) => {
    update({
      resourceType,
      operation: '',
      target: 'object',
      containerType: '',
      externalRefs: [],
      attributes: [],
    });
  };
  const chooseOperation = (operation: string) => {
    const selected = draftOperationChoice(draft, targetChoices, operation);
    update({
      operation,
      target: selected?.target ?? 'object',
      containerType: '',
      externalRefs: [],
      attributes: [],
    });
  };
  const chooseContainer = (containerType: string) => {
    update({ containerType, externalRefs: [] });
  };
  const changeDraft = (next: GrantDraft) => {
    setDraft(next);
    setError(null);
  };
  const chooseTarget = (target: GrantTarget) => {
    update({ target, externalRefs: [] });
  };
  const chooseExternalRefs = (refs: ResourceRef[]) => {
    update({ externalRefs: refs });
  };
  const toggleAttribute = (name: string, checked: boolean) => {
    update({
      attributes: checked
        ? [...draft.attributes, name]
        : draft.attributes.filter((entry) => entry !== name),
    });
  };

  async function save() {
    if (!canSubmit) return;
    setBusy(true);
    setError(null);
    try {
      await api.putResourceGrant(
        source.name,
        grantFromDraft(draft, targetChoice, destinationChoice),
      );
      await onSaved();
    } catch (cause) {
      setError(cause);
    } finally {
      setBusy(false);
    }
  }

  const title = editing ? t('resourceGrantEditTitle') : t('resourceGrantCreateTitle');
  let errorContent: ReactNode = null;
  if (error instanceof ApiError && error.status === 403) {
    errorContent = <NoPermission permission="settings.manage" />;
  } else if (error) {
    errorContent = (
      <p role="alert" className="text-sm text-danger">
        {t('resourceGrantError')}
      </p>
    );
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) onClose();
      }}
    >
      <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{t('resourceGrantsHelp')}</DialogDescription>
        </DialogHeader>
        {errorContent}
        {editing ? (
          <section className="flex min-w-0 flex-col gap-2 rounded-md border border-border bg-muted/30 p-3">
            <h3 className="text-sm font-medium">{t('resourceGrantKey')}</h3>
            <p className="text-xs text-muted-foreground">{t('resourceGrantKeyLocked')}</p>
            <GrantIdentity grant={editing} types={types} principalName={principalName} />
          </section>
        ) : null}
        <fieldset className="flex min-w-0 flex-col gap-3 border-0 p-0" disabled={busy}>
          <GrantScopeFields draft={draft} editing={editing !== null} onChange={changeDraft} />
          <GrantTypeSelect
            draft={draft}
            types={types}
            editing={editing !== null}
            onChange={chooseType}
          />
          <GrantOperationSelect
            draft={draft}
            typeChoices={typeChoices}
            targetChoices={targetChoices}
            editing={editing !== null}
            onChange={chooseOperation}
          />
          <GrantChooseHint draft={draft} />
          <GrantContainerSelect
            draft={draft}
            destinationChoices={destinationChoices}
            types={types}
            onChange={chooseContainer}
          />
          <GrantReferenceSection
            draft={draft}
            source={source}
            types={types}
            editing={editing !== null}
            targetChoice={targetChoice}
            onChange={chooseTarget}
          />
          <GrantDestinationHelp draft={draft} />
          <GrantExternalFields
            draft={draft}
            source={source}
            types={types}
            typeChoices={typeChoices}
            targetChoice={targetChoice}
            refType={refType}
            onChange={chooseExternalRefs}
          />
          <GrantAttributesSection
            draft={draft}
            targetChoice={targetChoice}
            attributes={attributes}
            onToggle={toggleAttribute}
          />
          <GrantNoChoicesHint draft={draft} typeChoices={typeChoices} choice={choice} />
        </fieldset>
        <div className="flex justify-end gap-2">
          <Button
            variant="outline"
            disabled={busy}
            onClick={() => {
              onClose();
            }}
          >
            {t('cancel')}
          </Button>
          <Button disabled={!canSubmit} onClick={() => void save()}>
            {t('resourceGrantSave')}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
