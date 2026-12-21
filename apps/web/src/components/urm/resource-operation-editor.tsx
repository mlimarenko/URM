import { useEffect, useRef, useState, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import {
  api,
  ApiError,
  type Permission,
  type ResourceAttributeSpec,
  type ResourceBatchSelection,
  type ResourceDestination,
  type ResourceObject,
  type ResourceOperationPlan,
  type ResourceOperationSpec,
  type ResourceOperationTicket,
  type ResourceRef,
  type ResourceTarget,
  type ResourceTypeSpec,
  type Source,
} from '@/api';
import { ResourceReferenceField } from '@/components/forms/resource-reference-field';
import { SchemaForm } from '@/components/forms/schema-form';
import { resourceReferenceSchema, type JsonObject } from '@/components/forms/schema-model';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { useSession } from '@/hooks/use-session';
import { useText } from '@/i18n/messages';
import { isResourceRef } from '@/lib/resource-identity';
import { ConfirmDangerous } from './confirm-dangerous';
import { FilterSelect } from './list-controls';
import {
  PlanChanges,
  PlanMetadata,
  ResourceBatchPanel,
  type ResourcePlanIntent,
} from './resource-batch-panel';
import {
  buildResourceOperationRequest,
  isDestructiveResourceOperation,
  isUnavailableResourceField,
  resourceOperationFields,
  resourceOperationSuppliedState,
  type ResourceOperationChannel,
  type ResourceOperationField,
} from './resource-operation-model';
import { ErrorState, NoPermission, SkeletonRows } from './states';

export interface SavedResourceOperation {
  kind: 'operation' | 'batch';
  id: string;
}

interface Observation {
  object: ResourceObject;
  observation_id: string;
}
export type ResourceOperationTarget =
  | { kind: 'object'; observation: Observation }
  | { kind: 'collection' }
  | { kind: 'collection-batch' }
  | { kind: 'selection'; refs: readonly ResourceRef[] }
  | { kind: 'ticket'; ticket: ResourceOperationTicket };

interface CollectionDraft {
  id: string;
  operation: string;
  selected: string[];
  values: JsonObject;
  parentRef: ResourceRef | null;
  destinationName: string;
}

function TargetIdentity({
  source,
  refs,
  title,
  count,
}: Readonly<{
  source: Source;
  refs: readonly TargetRef[];
  title: string;
  count?: number | undefined;
}>) {
  const t = useText();
  return (
    <section className="flex min-w-0 flex-col gap-1 text-sm" aria-label={title}>
      <h3 className="font-medium">{title}</h3>
      {count !== undefined ? <p>{t('resourceOperationTargetCount', { count })}</p> : null}
      <p className="break-words [overflow-wrap:anywhere]">{source.name}</p>
      {refs.map((ref) => (
        <p className="break-words [overflow-wrap:anywhere]" key={JSON.stringify(ref)}>
          {ref.source_id} · {ref.resource_type}
          {ref.external_id !== undefined ? ` · ${ref.external_id}` : ''}
        </p>
      ))}
    </section>
  );
}

function channelMessage(
  channel: ResourceOperationChannel,
):
  | 'resourceOperationInclude'
  | 'resourceOperationIncludeSecret'
  | 'resourceOperationIncludeSecurity' {
  if (channel === 'secret') return 'resourceOperationIncludeSecret';
  if (channel === 'security') return 'resourceOperationIncludeSecurity';
  return 'resourceOperationInclude';
}

function DestinationIdentity({
  destination,
  title,
}: Readonly<{ destination: ResourceDestination; title: string }>) {
  const t = useText();
  return (
    <section className="flex min-w-0 flex-col gap-1 text-sm" aria-label={title}>
      <h3 className="font-medium">{title}</h3>
      <p className="break-words [overflow-wrap:anywhere]">
        {t('resourceOperationDestinationParent')}: {destination.parent.source_id} ·{' '}
        {destination.parent.resource_type} · {destination.parent.external_id}
      </p>
      <p className="break-words [overflow-wrap:anywhere]">
        {t('resourceOperationDestinationName')}: {destination.name}
      </p>
    </section>
  );
}

function targetKindOf(target: ResourceOperationTarget): ResourceTarget['kind'] {
  if (target.kind === 'ticket') return target.ticket.request.target.kind;
  if (target.kind === 'collection' || target.kind === 'collection-batch') return 'collection';
  return 'object';
}

interface TargetRef {
  source_id: string;
  resource_type: string;
  external_id?: string;
}

function targetRefsOf(
  target: ResourceOperationTarget,
  ticket: ResourceOperationTicket | null,
  source: Source,
  type: ResourceTypeSpec,
): readonly TargetRef[] {
  if (ticket) return [ticket.request.target.ref];
  switch (target.kind) {
    case 'ticket':
      return [target.ticket.request.target.ref];
    case 'object':
      return [target.observation.object.ref];
    case 'collection':
    case 'collection-batch':
      return [{ source_id: source.id, resource_type: type.name }];
    default:
      return target.refs;
  }
}

/** Operations the current target and session can actually run. */
function operationCandidates(
  type: ResourceTypeSpec,
  target: ResourceOperationTarget,
  targetKind: ResourceTarget['kind'],
  can: (permission: Permission) => boolean,
): ResourceOperationSpec[] {
  if (!can('sources.manage')) return [];
  return type.operations.filter((item) => {
    if (item.target !== targetKind) return false;
    if (item.managed_by !== 'resource') return false;
    if (item.effect === 'access') return false;
    if (item.guarantee === 'access_owner') return false;
    if (target.kind === 'collection-batch' && item.effect !== 'create') return false;
    if (!can(item.permission as Permission)) return false;
    if (target.kind === 'ticket' && item.guarantee !== target.ticket.request.required_guarantee)
      return false;
    return (
      target.kind !== 'object' || target.observation.object.supported_operations.includes(item.name)
    );
  });
}

interface OperationFormProps {
  source: Source;
  declaredTypes: ResourceTypeSpec[];
  target: ResourceOperationTarget;
  operations: readonly ResourceOperationSpec[];
  operationName: string;
  operation: ResourceOperationSpec;
  fields: readonly ResourceOperationField[];
  schema: Record<string, unknown>;
  secretNames: readonly string[];
  selected: readonly string[];
  values: JsonObject;
  parentRef: ResourceRef | null;
  destinationName: string;
  disabled: boolean;
  onOperationChange: (name: string) => void;
  onToggleField: (name: string, checked: boolean) => void;
  onNullToggle: (name: string) => void;
  onValuesChange: (values: JsonObject) => void;
  onParentRefChange: (ref: ResourceRef | null) => void;
  onDestinationNameChange: (name: string) => void;
  onDraftReset: () => void;
}

/** Operation choice, writable names, their values and the destination selector. */
function OperationFieldsPanel({
  source,
  declaredTypes,
  target,
  operations,
  operationName,
  operation,
  fields,
  schema,
  secretNames,
  selected,
  values,
  parentRef,
  destinationName,
  disabled,
  onOperationChange,
  onToggleField,
  onNullToggle,
  onValuesChange,
  onParentRefChange,
  onDestinationNameChange,
  onDraftReset,
}: Readonly<OperationFormProps>) {
  const t = useText();
  return (
    <fieldset disabled={disabled} className="flex min-w-0 flex-col gap-3 border-0 p-0">
      <FilterSelect
        label={t('resourceOperation')}
        value={operationName}
        options={operations.map((item) => ({ value: item.name, label: item.name }))}
        onChange={onOperationChange}
      />
      <div className="flex flex-col gap-2">
        {fields.map(({ attribute, channel }) => {
          const unavailable = isUnavailableResourceField(
            { attribute, channel },
            target.kind === 'object' ? target.observation.object : undefined,
          );
          return (
            <div key={attribute.name} className="flex flex-wrap items-center gap-2">
              <label className="flex items-center gap-2">
                <Checkbox
                  checked={selected.includes(attribute.name)}
                  disabled={unavailable && !selected.includes(attribute.name)}
                  onCheckedChange={(checked) => {
                    onToggleField(attribute.name, checked === true);
                  }}
                />
                {t(channelMessage(channel), { name: attribute.title })}
              </label>
              {unavailable ? (
                <span className="text-xs text-muted-foreground">{t('resourceUnavailable')}</span>
              ) : null}
              {selected.includes(attribute.name) &&
              attribute.nullable &&
              attribute.visibility !== 'secret' ? (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    onNullToggle(attribute.name);
                  }}
                >
                  {t('resourceOperationNull')}
                </Button>
              ) : null}
            </div>
          );
        })}
      </div>
      <SchemaForm
        schema={schema}
        value={values}
        onChange={onValuesChange}
        secretMode="reference"
        secretNames={[...secretNames]}
        attempted={false}
      />
      {operation.destination === 'required' ? (
        <section
          aria-label={t('resourceOperationDestinationChoose')}
          className="flex min-w-0 flex-col gap-2"
        >
          <h3 className="text-sm font-medium">{t('resourceOperationDestinationChoose')}</h3>
          <p className="text-xs text-muted-foreground">{t('resourceOperationDestinationHelp')}</p>
          <ResourceReferenceField
            title={t('resourceOperationDestinationParent')}
            label={t('resourceOperationDestinationParent')}
            help={null}
            value={parentRef}
            multiple={false}
            readOnly={false}
            scope={{
              source,
              types: declaredTypes.filter((item) => item.read.get),
            }}
            onChange={(value) => {
              onParentRefChange(isResourceRef(value) ? value : null);
              onDraftReset();
            }}
          />
          <label className="flex min-w-0 flex-col gap-1">
            <span className="text-xs font-medium">{t('resourceOperationDestinationName')}</span>
            <Input
              value={destinationName}
              maxLength={2048}
              aria-label={t('resourceOperationDestinationName')}
              onChange={(event) => {
                onDestinationNameChange(event.target.value);
                onDraftReset();
              }}
            />
          </label>
        </section>
      ) : null}
    </fieldset>
  );
}

/** Draft list of a batch report and the button that plans it. */
function CollectionDraftsSection({
  batch,
  drafts,
  editing,
  locked,
  planned,
  busy,
  suppliedMissing,
  onSave,
  onCancelEdit,
  onEdit,
  onRemove,
  onPlan,
}: Readonly<{
  batch: boolean;
  drafts: readonly CollectionDraft[];
  editing: string | null;
  locked: boolean;
  planned: boolean;
  busy: boolean;
  suppliedMissing: boolean;
  onSave: () => void;
  onCancelEdit: () => void;
  onEdit: (draft: CollectionDraft) => void;
  onRemove: (draft: CollectionDraft) => void;
  onPlan: () => void;
}>) {
  const t = useText();
  if (!batch)
    return (
      <Button disabled={busy || planned || locked || suppliedMissing} onClick={onPlan}>
        {t('resourceOperationPlan')}
      </Button>
    );
  return (
    <>
      <Button
        disabled={busy || locked || suppliedMissing || (!editing && drafts.length >= 128)}
        onClick={onSave}
      >
        {t(editing ? 'resourceDraftSave' : 'resourceDraftAdd')}
      </Button>
      {editing ? (
        <Button variant="outline" disabled={locked} onClick={onCancelEdit}>
          {t('resourceDraftCancel')}
        </Button>
      ) : null}
      <section
        aria-label={t('resourceDraftCount', { count: drafts.length })}
        className="flex flex-col gap-2"
      >
        <p>{t('resourceDraftCount', { count: drafts.length })}</p>
        {drafts.map((draft, index) => (
          <div key={draft.id} className="flex flex-wrap items-center gap-2">
            <span>
              {index + 1}. {draft.operation}
            </span>
            <Button
              variant="outline"
              size="sm"
              disabled={locked}
              onClick={() => {
                onEdit(draft);
              }}
            >
              {t('resourceDraftEdit', { number: index + 1 })}
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={locked}
              onClick={() => {
                onRemove(draft);
              }}
            >
              {t('resourceDraftRemove', { number: index + 1 })}
            </Button>
          </div>
        ))}
      </section>
      <Button disabled={busy || locked || Boolean(editing) || drafts.length === 0} onClick={onPlan}>
        {t('resourceOperationPlan')}
      </Button>
    </>
  );
}

/** Planned or executed ticket: status, plan, result and the follow-up actions. */
function OperationTicketSection({
  ticket,
  safePlan,
  planIntent,
  run,
  source,
  busy,
  uncertain,
  locked,
  fromTicket,
  hasOperation,
  canStart,
  onRefresh,
  onReset,
  onConfirm,
}: Readonly<{
  ticket: ResourceOperationTicket;
  safePlan: ResourceOperationPlan;
  planIntent: ResourcePlanIntent | null;
  run: { id: string } | undefined;
  source: Source;
  busy: boolean;
  uncertain: boolean;
  locked: boolean;
  fromTicket: boolean;
  hasOperation: boolean;
  canStart: boolean;
  onRefresh: () => void;
  onReset: () => void;
  onConfirm: () => void;
}>) {
  const t = useText();
  const planned = ticket.status === 'planned' && !uncertain;
  return (
    <section className="flex min-w-0 flex-col gap-2">
      <p>{t('resourceOperationStatus', { status: ticket.status })}</p>
      {planIntent ? (
        <PlanMetadata plan={safePlan} intent={planIntent} />
      ) : (
        <p role="alert">{t('resourceOperationDescriptorMissing')}</p>
      )}
      <PlanChanges plan={safePlan} />
      {ticket.plan.destination ? (
        <DestinationIdentity
          destination={ticket.plan.destination}
          title={t('resourceOperationDestination')}
        />
      ) : null}
      {uncertain || ticket.status === 'unknown' ? (
        <p role="alert">{t('resourceOperationUnknown')}</p>
      ) : null}
      {ticket.error && ticket.status !== 'unknown' ? (
        <p role="alert">{t('resourceOperationFailed')}</p>
      ) : null}
      {ticket.result ? (
        <p>
          {ticket.result.status} · {ticket.result.changed_attributes.join(', ')}
        </p>
      ) : null}
      {ticket.result?.resource ? (
        <TargetIdentity
          source={source}
          refs={[ticket.result.resource.ref]}
          title={t('resourceOperationResultIdentity')}
        />
      ) : null}
      {run ? (
        <Button asChild variant="outline" size="sm">
          <Link to="/runs/$id" params={{ id: run.id }}>
            {t('openRun')}
          </Link>
        </Button>
      ) : null}
      <Button variant="outline" disabled={busy} onClick={onRefresh}>
        {t('resourceRefresh')}
      </Button>
      {!fromTicket && planned && !locked ? (
        <Button variant="outline" disabled={busy} onClick={onReset}>
          {t('resourceOperationDiscard')}
        </Button>
      ) : null}
      {hasOperation && planned && !locked ? (
        <Button disabled={busy || !canStart} onClick={onConfirm}>
          {t('resourceOperationConfirm')}
        </Button>
      ) : null}
    </section>
  );
}

/** Final confirmation of one plan; a destructive operation states its own wording. */
function OperationConfirmDialog({
  open,
  onOpenChange,
  destructive,
  ticket,
  planIntent,
  source,
  targetRefs,
  selectionCount,
  busy,
  onConfirm,
}: Readonly<{
  open: boolean;
  onOpenChange: (open: boolean) => void;
  destructive: ResourceOperationSpec | null;
  ticket: ResourceOperationTicket | null;
  planIntent: ResourcePlanIntent | null;
  source: Source;
  targetRefs: readonly TargetRef[];
  selectionCount: number | undefined;
  busy: boolean;
  onConfirm: () => void;
}>) {
  const t = useText();
  return (
    <ConfirmDangerous
      open={open}
      onOpenChange={onOpenChange}
      title={destructive ? t('resourceOperationDestructiveTitle') : t('resourceOperationConfirm')}
      description={
        destructive
          ? t('resourceOperationDestructiveDescription', { name: destructive.name })
          : t('resourceOperationImpact')
      }
      confirmWord={destructive ? destructive.name : t('resourceOperationWord')}
      confirmLabel={t('resourceOperationConfirm')}
      consequences={[
        destructive ? t('resourceOperationDestructive') : t('resourceOperationImpact'),
      ]}
      extra={
        <>
          {planIntent && ticket ? (
            <PlanMetadata plan={ticket.plan} intent={planIntent} />
          ) : (
            <TargetIdentity
              source={source}
              refs={targetRefs}
              title={t('resourceOperationTarget')}
              count={selectionCount}
            />
          )}
          {ticket?.request.destination ? (
            <DestinationIdentity
              destination={ticket.request.destination}
              title={t('resourceOperationDestination')}
            />
          ) : null}
        </>
      }
      pending={busy}
      onConfirm={onConfirm}
    />
  );
}

function fieldSchema(attribute: ResourceAttributeSpec): Record<string, unknown> {
  if (attribute.visibility === 'secret')
    return { type: 'string', title: attribute.title, format: 'urm-secret-ref' };
  switch (attribute.value_type) {
    case 'reference':
      return { ...resourceReferenceSchema, title: attribute.title };
    case 'reference_list':
      return {
        type: 'array',
        title: attribute.title,
        items: resourceReferenceSchema,
        uniqueItems: true,
        maxItems: 128,
      };
    case 'string_list':
      return { type: 'array', title: attribute.title, items: { type: 'string' } };
    case 'datetime':
      return { type: 'string', title: attribute.title, format: 'date-time' };
    default:
      return { type: attribute.value_type, title: attribute.title };
  }
}

function initialOperationName(
  target: ResourceOperationTarget,
  operations: readonly ResourceOperationSpec[],
): string {
  if (target.kind === 'ticket') return target.ticket.request.operation;
  return operations[0]?.name ?? '';
}

function initialTicket(target: ResourceOperationTarget): ResourceOperationTicket | null {
  if (target.kind === 'ticket') return target.ticket;
  return null;
}

function hasSecretField(fields: readonly ResourceOperationField[]): boolean {
  return fields.some((field) => field.attribute.visibility === 'secret');
}

/** Only a session with secrets.manage may pick a declared secret reference. */
function selectsSecrets(
  fields: readonly ResourceOperationField[],
  canManageSecrets: boolean,
): boolean {
  if (!canManageSecrets) return false;
  return hasSecretField(fields);
}

function suppliedStateOf(
  operation: ResourceOperationSpec | undefined,
  fields: readonly ResourceOperationField[],
  values: JsonObject,
): 'not_required' | 'missing' | 'supplied' {
  if (!operation) return 'not_required';
  return resourceOperationSuppliedState(operation, fields, values);
}

/** A session without secrets.manage keeps the declared secret field but cannot supply it. */
function visibleOperationFields(
  fields: readonly ResourceOperationField[],
  canManageSecrets: boolean,
): readonly ResourceOperationField[] {
  if (canManageSecrets) return fields;
  return fields.filter((field) => field.attribute.visibility !== 'secret');
}

function withholdsSecret(
  fields: readonly ResourceOperationField[],
  canManageSecrets: boolean,
): boolean {
  if (canManageSecrets) return false;
  return hasSecretField(fields);
}

function operationSchema(
  attributes: readonly ResourceAttributeSpec[],
  selected: readonly string[],
  values: JsonObject,
): Record<string, unknown> {
  const chosen = attributes.filter(
    (attribute) => selected.includes(attribute.name) && values[attribute.name] !== null,
  );
  return {
    type: 'object',
    properties: Object.fromEntries(
      chosen.map((attribute) => [attribute.name, fieldSchema(attribute)]),
    ),
  };
}

type RunItems = NonNullable<Awaited<ReturnType<typeof api.listRuns>>['items']>;

function ticketRun(
  items: RunItems | undefined,
  ticket: ResourceOperationTicket | null,
): RunItems[number] | undefined {
  if (!ticket?.temporal_run_id) return undefined;
  return items?.find((item) => item.temporal_run_id === ticket.temporal_run_id);
}

/** A plan diff shows a changed value only where the descriptor declares it public. */
function redactedPlan(plan: ResourceOperationPlan, type: ResourceTypeSpec): ResourceOperationPlan {
  return {
    ...plan,
    changes: plan.changes.map((change) => ({
      ...change,
      redacted:
        change.redacted ||
        type.attributes.find((attribute) => attribute.name === change.attribute)?.visibility !==
          'public',
    })),
  };
}

/**
 * The plan carries no operation or effect, so both the plan and the final confirmation
 * read them from the public descriptor of the requested action.
 */
function requestedOperation(
  type: ResourceTypeSpec,
  ticket: ResourceOperationTicket | null,
): ResourceOperationSpec | undefined {
  if (!ticket) return undefined;
  return type.operations.find((item) => item.name === ticket.request.operation);
}

function planIntentOf(
  ticket: ResourceOperationTicket | null,
  operation: ResourceOperationSpec | undefined,
): ResourcePlanIntent | null {
  if (!ticket || !operation) return null;
  return { operation, targets: [ticket.request.target] };
}

function destructiveOperation(
  operation: ResourceOperationSpec | undefined,
): ResourceOperationSpec | null {
  if (operation && isDestructiveResourceOperation(operation)) return operation;
  return null;
}

function selectionTargetCount(
  target: ResourceOperationTarget,
  refs: readonly TargetRef[],
): number | undefined {
  if (target.kind === 'selection') return refs.length;
  return undefined;
}

/** Why a declared field cannot be supplied in this session. */
function RequirementHint({
  withheld,
  suppliedMissing,
}: Readonly<{ withheld: boolean; suppliedMissing: boolean }>) {
  const t = useText();
  if (withheld)
    return (
      <p className="text-xs text-muted-foreground">{t('resourceOperationSecretPermission')}</p>
    );
  if (suppliedMissing)
    return (
      <p className="text-xs text-muted-foreground">{t('resourceOperationSuppliedRequired')}</p>
    );
  return null;
}

async function readTicket(source: Source, id: string) {
  const ticket = await api.getResourceOperation(source.name, id);
  if (
    ticket.id !== id ||
    ticket.source_id !== source.id ||
    ticket.request.target.ref.source_id !== source.id
  )
    throw new ApiError(409, '', 'identity_mismatch');
  return ticket;
}

export function ResourceOperationEditor({
  source,
  type,
  declaredTypes,
  target,
  onClose,
  onSaved,
}: Readonly<{
  source: Source;
  type: ResourceTypeSpec;
  /** Every type declared by the same provider spec; a destination parent is chosen from them. */
  declaredTypes: ResourceTypeSpec[];
  target: ResourceOperationTarget;
  onClose: () => void;
  onSaved?: ((saved: SavedResourceOperation) => void) | undefined;
}>) {
  const t = useText();
  const { can } = useSession();
  const targetKind = targetKindOf(target);
  const operations = operationCandidates(type, target, targetKind, can);
  const [operationName, setOperationName] = useState(() =>
    initialOperationName(target, operations),
  );
  const operation = operations.find((item) => item.name === operationName);
  const [selected, setSelected] = useState<string[]>([]);
  const [values, setValues] = useState<JsonObject>({});
  const [ticket, setTicket] = useState<ResourceOperationTicket | null>(() => initialTicket(target));
  const [selection, setSelection] = useState<ResourceBatchSelection[] | null>(null);
  const [failures, setFailures] = useState<string[]>([]);
  const [error, setError] = useState(false);
  const [uncertain, setUncertain] = useState(false);
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState(false);
  useEffect(() => {
    if (busy || error || !ticket || !['queued', 'running'].includes(ticket.status)) return;
    let active = true;
    const timer = window.setTimeout(() => {
      void readTicket(source, ticket.id).then(
        (updated) => {
          if (active) setTicket(updated);
        },
        () => {
          if (active) setError(true);
        },
      );
    }, 1500);
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [busy, error, source, ticket]);
  const [parentRef, setParentRef] = useState<ResourceRef | null>(null);
  const [destinationName, setDestinationName] = useState('');
  const [drafts, setDrafts] = useState<CollectionDraft[]>([]);
  const [editing, setEditing] = useState<string | null>(null);
  const key = useRef(crypto.randomUUID());
  const fields = operation ? resourceOperationFields(type, operation) : [];
  const canManageSecrets = can('secrets.manage');
  const visibleFields = visibleOperationFields(fields, canManageSecrets);
  const withheldSecret = withholdsSecret(fields, canManageSecrets);
  const suppliedState = suppliedStateOf(operation, fields, values);
  const secrets = useQuery({
    queryKey: ['secrets'],
    queryFn: api.listSecrets,
    enabled: selectsSecrets(fields, canManageSecrets),
  });
  const runs = useQuery({
    queryKey: ['runs', 'resource-operation', source.id, ticket?.temporal_run_id],
    queryFn: () =>
      api.listRuns({ source_id: source.id, temporal_run_id: ticket?.temporal_run_id ?? undefined }),
    enabled: Boolean(ticket?.temporal_run_id) && can('runs.read'),
    retry: false,
  });
  const run = ticketRun(runs.data?.items, ticket);
  const reset = () => {
    setTicket(null);
    setSelection(null);
    setFailures([]);
    setError(false);
    setUncertain(false);
    key.current = crypto.randomUUID();
  };
  const attributes = visibleFields.map((field) => field.attribute);
  const schema = operationSchema(attributes, selected, values);
  const objectTarget = (ref: ResourceRef): ResourceTarget => ({ kind: 'object', ref });
  const targetRefs = targetRefsOf(target, ticket, source, type);
  /** The draft keeps the chosen secret name; the model owns channel rules and the wire transport. */
  const chosenValues = () =>
    Object.fromEntries(
      selected
        .filter((name) => Object.hasOwn(values, name) && values[name] !== undefined)
        .map((name) => [name, values[name]]),
    );
  const chosenDestination = (): ResourceDestination | null =>
    operation?.destination === 'required' && parentRef
      ? { parent: parentRef, name: destinationName }
      : null;
  const collectionTarget = (): ResourceTarget => ({
    kind: 'collection',
    ref: { source_id: source.id, resource_type: type.name },
  });
  const clearDraftForm = () => {
    setSelected([]);
    setValues({});
    setParentRef(null);
    setDestinationName('');
    setEditing(null);
    setError(false);
  };
  const toggleField = (name: string, checked: boolean) => {
    setSelected((previous) =>
      checked ? [...previous, name] : previous.filter((item) => item !== name),
    );
    const observed =
      target.kind === 'object' ? target.observation.object.attributes[name] : undefined;
    setValues((previous) => {
      if (checked && typeof observed === 'boolean') return { ...previous, [name]: observed };
      return Object.fromEntries(Object.entries(previous).filter(([key]) => key !== name));
    });
    reset();
  };
  const toggleNull = (name: string) => {
    setValues((previous) => ({
      ...previous,
      [name]: previous[name] === null ? undefined : null,
    }));
    reset();
  };
  const applyValues = (next: JsonObject) => {
    setValues({
      ...next,
      ...Object.fromEntries(Object.entries(values).filter(([, value]) => value === null)),
    });
    reset();
  };
  const editDraft = (draft: CollectionDraft) => {
    setEditing(draft.id);
    setOperationName(draft.operation);
    setSelected([...draft.selected]);
    setValues(structuredClone(draft.values));
    setParentRef(draft.parentRef ? { ...draft.parentRef } : null);
    setDestinationName(draft.destinationName);
    setError(false);
  };
  const removeDraft = (draft: CollectionDraft) => {
    setDrafts((previous) => previous.filter((item) => item.id !== draft.id));
    if (editing === draft.id) clearDraftForm();
  };
  function saveDraft() {
    if (target.kind !== 'collection-batch' || !operation || selection || busy) return;
    if (!editing && drafts.length >= 128) return;
    try {
      const nextValues = chosenValues();
      if (selected.some((name) => !Object.hasOwn(nextValues, name))) throw new Error('invalid');
      buildResourceOperationRequest(
        type,
        operation,
        collectionTarget(),
        nextValues,
        undefined,
        chosenDestination(),
      );
      const draft: CollectionDraft = {
        id: editing ?? crypto.randomUUID(),
        operation: operation.name,
        selected: [...selected],
        values: structuredClone(values),
        parentRef: parentRef ? { ...parentRef } : null,
        destinationName,
      };
      setDrafts((previous) =>
        editing
          ? previous.map((item) => (item.id === editing ? draft : item))
          : [...previous, draft],
      );
      clearDraftForm();
    } catch {
      setError(true);
    }
  }
  function prepareDrafts() {
    if (
      target.kind !== 'collection-batch' ||
      selection ||
      busy ||
      editing ||
      !drafts.length ||
      drafts.length > 128
    )
      return;
    try {
      const next: ResourceBatchSelection[] = drafts.map((draft) => {
        const itemOperation = operations.find((item) => item.name === draft.operation);
        if (!itemOperation) throw new Error('unsupported');
        const itemFields = resourceOperationFields(type, itemOperation);
        if (
          !canManageSecrets &&
          draft.selected.some((name) =>
            itemFields.some(
              (field) => field.attribute.name === name && field.attribute.visibility === 'secret',
            ),
          )
        )
          throw new Error('permission');
        const itemValues = Object.fromEntries(
          draft.selected.map((name) => {
            if (!Object.hasOwn(draft.values, name) || draft.values[name] === undefined)
              throw new Error('invalid');
            return [name, draft.values[name]];
          }),
        );
        const destination =
          itemOperation.destination === 'required' && draft.parentRef
            ? { parent: draft.parentRef, name: draft.destinationName }
            : null;
        return {
          kind: 'request',
          request: buildResourceOperationRequest(
            type,
            itemOperation,
            collectionTarget(),
            itemValues,
            undefined,
            destination,
          ),
          observation_id: null,
        };
      });
      setError(false);
      setSelection(next);
    } catch {
      setError(true);
    }
  }
  async function read(ref: ResourceRef): Promise<Observation> {
    const result = await api.readResource(source.name, { kind: 'get', ref });
    if (result.status !== 'succeeded' || !result.result || !('ref' in result.result))
      throw new Error('read');
    if (!result.result.supported_operations.includes(operationName)) throw new Error('unsupported');
    return { object: result.result, observation_id: result.id };
  }
  async function prepare() {
    if (
      target.kind === 'ticket' ||
      target.kind === 'collection-batch' ||
      !operation ||
      busy ||
      suppliedState === 'missing'
    )
      return;
    setBusy(true);
    setError(false);
    setFailures([]);
    try {
      const nextValues = chosenValues();
      if (selected.some((name) => !Object.hasOwn(nextValues, name))) throw new Error('invalid');
      if (target.kind === 'selection') {
        if (!target.refs.length || target.refs.length > 128) throw new Error('invalid');
        const results = await Promise.all(
          target.refs.map(async (ref) => {
            try {
              const observation = await read(ref);
              return {
                ref,
                selection: {
                  kind: 'request' as const,
                  request: buildResourceOperationRequest(
                    type,
                    operation,
                    objectTarget(ref),
                    nextValues,
                    observation.object,
                    chosenDestination(),
                  ),
                  observation_id: observation.observation_id,
                },
              };
            } catch {
              return { ref, selection: null };
            }
          }),
        );
        const failed = results
          .filter((item) => !item.selection)
          .map((item) => item.ref.external_id);
        setFailures(failed);
        if (!failed.length)
          setSelection(results.flatMap((item) => (item.selection ? [item.selection] : [])));
      } else {
        const ref: ResourceTarget =
          target.kind === 'collection'
            ? { kind: 'collection', ref: { source_id: source.id, resource_type: type.name } }
            : objectTarget(target.observation.object.ref);
        const request = buildResourceOperationRequest(
          type,
          operation,
          ref,
          nextValues,
          target.kind === 'object' ? target.observation.object : undefined,
          chosenDestination(),
        );
        const result = await api.planResourceOperation(source.name, {
          request,
          observation_id: target.kind === 'object' ? target.observation.observation_id : null,
          idempotency_key: key.current,
        });
        setTicket(result);
        onSaved?.({ kind: 'operation', id: result.id });
      }
    } catch {
      setError(true);
    } finally {
      setBusy(false);
    }
  }
  async function refresh(id: string) {
    setBusy(true);
    try {
      const result = await readTicket(source, id);
      setError(false);
      setTicket(result);
      onSaved?.({ kind: 'operation', id });
      setUncertain(false);
    } catch {
      setError(true);
    } finally {
      setBusy(false);
    }
  }
  async function execute() {
    if (!ticket || !operation || ticket.status !== 'planned' || uncertain || busy) return;
    setBusy(true);
    setConfirm(false);
    try {
      setTicket(await api.executeResourceOperation(source.name, ticket.id));
    } catch {
      setUncertain(true);
    } finally {
      setBusy(false);
    }
  }
  const safePlan = ticket ? redactedPlan(ticket.plan, type) : null;
  const planOperation = requestedOperation(type, ticket);
  const planIntent = planIntentOf(ticket, planOperation);
  const destructiveIntent = destructiveOperation(planOperation);
  const empty = !operation && !ticket;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) onClose();
      }}
    >
      <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-3xl">
        <DialogHeader>
          <DialogTitle>{t('resourceOperation')}</DialogTitle>
          <DialogDescription>{t('resourceOperationImpact')}</DialogDescription>
        </DialogHeader>
        <TargetIdentity
          source={source}
          refs={targetRefs}
          title={t('resourceOperationTarget')}
          count={selectionTargetCount(target, targetRefs)}
        />
        {empty ? <p>{t('resourceOperationNone')}</p> : null}
        {!empty && target.kind !== 'ticket' && operation ? (
          <>
            <OperationFieldsPanel
              source={source}
              declaredTypes={declaredTypes}
              target={target}
              operations={operations}
              operationName={operationName}
              operation={operation}
              fields={visibleFields}
              schema={schema}
              secretNames={(secrets.data ?? []).map((item) => item.name)}
              selected={selected}
              values={values}
              parentRef={parentRef}
              destinationName={destinationName}
              disabled={busy || Boolean(ticket) || Boolean(selection)}
              onOperationChange={(value) => {
                setOperationName(value);
                setSelected([]);
                setValues({});
                setParentRef(null);
                setDestinationName('');
                reset();
              }}
              onToggleField={toggleField}
              onNullToggle={toggleNull}
              onValuesChange={applyValues}
              onParentRefChange={setParentRef}
              onDestinationNameChange={setDestinationName}
              onDraftReset={reset}
            />
            <RequirementHint
              withheld={withheldSecret}
              suppliedMissing={suppliedState === 'missing'}
            />
            <CollectionDraftsSection
              batch={target.kind === 'collection-batch'}
              drafts={drafts}
              editing={editing}
              locked={Boolean(selection)}
              planned={Boolean(ticket)}
              busy={busy}
              suppliedMissing={suppliedState === 'missing'}
              onSave={saveDraft}
              onCancelEdit={clearDraftForm}
              onEdit={editDraft}
              onRemove={removeDraft}
              onPlan={() => {
                if (target.kind === 'collection-batch') prepareDrafts();
                else void prepare();
              }}
            />
          </>
        ) : null}
        {error ? <p role="alert">{t('resourceOperationError')}</p> : null}
        {failures.map((name) => (
          <p role="alert" className="break-all" key={name}>
            {t('resourceOperationReadError', { name })}
          </p>
        ))}
        {ticket && safePlan ? (
          <OperationTicketSection
            ticket={ticket}
            safePlan={safePlan}
            planIntent={planIntent}
            run={run}
            source={source}
            busy={busy}
            uncertain={uncertain}
            locked={Boolean(selection)}
            fromTicket={target.kind === 'ticket'}
            hasOperation={operation !== undefined}
            canStart={can('runs.start')}
            onRefresh={() => {
              void refresh(ticket.id);
            }}
            onReset={reset}
            onConfirm={() => {
              setConfirm(true);
            }}
          />
        ) : null}
        {selection ? (
          <ResourceBatchPanel
            sourceName={source.name}
            sourceId={source.id}
            types={declaredTypes}
            selection={selection}
            onBatchIdChange={(id) => onSaved?.({ kind: 'batch', id })}
            onOpenOperation={(id) => {
              void refresh(id);
            }}
            prepareRetry={async (item) => {
              if (item.target.kind !== 'object' || !operation) return null;
              const observation = await read(item.target.ref);
              return {
                planning: {
                  request: buildResourceOperationRequest(
                    type,
                    operation,
                    item.target,
                    chosenValues(),
                    observation.object,
                    chosenDestination(),
                  ),
                  observation_id: observation.observation_id,
                },
              };
            }}
          />
        ) : null}
        <OperationConfirmDialog
          open={confirm}
          onOpenChange={setConfirm}
          destructive={destructiveIntent}
          ticket={ticket}
          planIntent={planIntent}
          source={source}
          targetRefs={targetRefs}
          selectionCount={selectionTargetCount(target, targetRefs)}
          busy={busy}
          onConfirm={() => {
            void execute();
          }}
        />
      </DialogContent>
    </Dialog>
  );
}

/** Recovery reads accepted tickets; it never reconstructs an intent from a draft or a fresh Get. */
export function SavedResourceOperationView({
  source,
  types,
  saved,
  onClose,
  onSaved,
}: Readonly<{
  source: Source;
  types: ResourceTypeSpec[];
  saved: SavedResourceOperation;
  onClose: () => void;
  onSaved: (saved: SavedResourceOperation) => void;
}>) {
  const t = useText();
  const { can } = useSession();
  const validId = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(saved.id);
  const query = useQuery({
    queryKey: ['resource-operation', source.id, saved.id],
    enabled: can('sources.manage') && validId && saved.kind === 'operation',
    retry: false,
    queryFn: () => readTicket(source, saved.id),
  });
  const type = types.find((item) => item.name === query.data?.request.target.ref.resource_type);
  if (
    can('sources.manage') &&
    validId &&
    saved.kind === 'operation' &&
    query.data &&
    type &&
    !query.isError
  )
    return (
      <ResourceOperationEditor
        key={saved.id}
        source={source}
        type={type}
        declaredTypes={types}
        target={{ kind: 'ticket', ticket: query.data }}
        onClose={onClose}
        onSaved={onSaved}
      />
    );
  let content: ReactNode;
  if (!can('sources.manage')) {
    content = <NoPermission permission="sources.manage" />;
  } else if (!validId) {
    content = <p role="alert">{t('resourceOperationRecoveryInvalid')}</p>;
  } else if (saved.kind === 'batch') {
    content = (
      <ResourceBatchPanel
        sourceName={source.name}
        sourceId={source.id}
        types={types}
        batchId={saved.id}
        onOpenOperation={(id) => {
          onSaved({ kind: 'operation', id });
        }}
      />
    );
  } else if (query.isPending) {
    content = <SkeletonRows />;
  } else if (query.error instanceof ApiError && query.error.status === 404) {
    content = <p role="alert">{t('resourceOperationMissing')}</p>;
  } else if (query.error) {
    content = <ErrorState error={query.error} onRetry={query.refetch} />;
  } else {
    content = <p role="alert">{t('resourcesUnsupported')}</p>;
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-3xl">
        <DialogHeader className={saved.kind === 'batch' ? 'sr-only' : undefined}>
          <DialogTitle>
            {t(saved.kind === 'batch' ? 'batchTitle' : 'resourceOperation')}
          </DialogTitle>
          <DialogDescription>{t('resourceOperationRecovery')}</DialogDescription>
        </DialogHeader>
        {content}
        <Button type="button" variant="outline" onClick={onClose}>
          {t('resourceOperationRecoveryClose')}
        </Button>
      </DialogContent>
    </Dialog>
  );
}
