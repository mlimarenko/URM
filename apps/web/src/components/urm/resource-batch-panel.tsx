import { useEffect, useRef, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  api,
  ApiError,
  type ResourceBatchAttempt,
  type ResourceBatchItem,
  type ResourceBatchRetryItem,
  type ResourceBatchRoundMember,
  type ResourceBatchSelection,
  type ResourceBatchTicket,
  type ResourceOperationPlan,
  type ResourceOperationSpec,
  type ResourceTarget,
  type ResourceTypeSpec,
} from '@/api';
import { isResourcePlanLimitation } from '@/api/resource-plan-limitations';
import { useSession } from '@/hooks/use-session';
import { useText, type MessageKey } from '@/i18n/messages';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { Dialog, DialogContent, DialogTitle } from '@/components/ui/dialog';
import { Disclosure, Panel, PanelHeader, Pill, type Tone } from './primitives';
import { findResourceOperation } from './resource-operation-model';
import { ResourcePlanLimitations } from './resource-plan-limitations';

interface Props {
  sourceName: string;
  sourceId: string;
  /** Provider descriptor list: its operations own the plan's semantics and effect. */
  types: readonly ResourceTypeSpec[];
  selection?: readonly ResourceBatchSelection[];
  batchId?: string | null;
  onBatchIdChange?: (id: string) => void;
  prepareRetry?: (
    item: ResourceBatchItem,
  ) => Promise<Omit<ResourceBatchRetryItem, 'item_id'> | null>;
  onOpenOperation?: (operationId: string) => void;
}

const EMPTY: readonly ResourceBatchSelection[] = [];
type CreateInput = Parameters<typeof api.createResourceBatch>[1];
type RetryInput = Parameters<typeof api.retryResourceBatch>[2];

function targetOf(item: ResourceBatchSelection) {
  return item.kind === 'ticket' ? item.target : item.request.target;
}

function latest(item: ResourceBatchItem) {
  return item.attempts.at(-1);
}

function admission(batch: ResourceBatchTicket, item: ResourceBatchItem) {
  const attempt = latest(item);
  return batch.rounds
    .flatMap((round) => round.members)
    .findLast((member) => member.attempt_id === attempt?.id);
}

function retryKind(
  batch: ResourceBatchTicket,
  item: ResourceBatchItem,
): 'reuse' | 'prepare' | null {
  const attempt = latest(item);
  if (!attempt) return null;
  const status = attempt.ticket?.status;
  if (status === 'succeeded' || status === 'unknown' || status === 'queued' || status === 'running')
    return null;
  if (status === 'planned') {
    const history = batch.rounds
      .flatMap((round) => round.members)
      .filter((member) => member.attempt_id === attempt.id);
    if (history.some((member) => member.admission === 'admitted')) return null;
    return history.some(
      (member) => member.admission === 'denied' && member.denial_code === 'conflict',
    )
      ? 'prepare'
      : 'reuse';
  }
  if (status === 'failed' || attempt.planning_failure) return 'prepare';
  return null;
}

function display(value: unknown): string {
  if (typeof value === 'string') return value;
  if (value === undefined) return '—';
  return JSON.stringify(value);
}

function validPlan(value: unknown): boolean {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
  const plan = value as Record<string, unknown>;
  if (
    typeof plan.guarantee !== 'string' ||
    ![
      'backend_atomic',
      'observed_write',
      'observed_precondition',
      'create',
      'read_only',
      'access_owner',
    ].includes(plan.guarantee)
  )
    return false;
  if (plan.serialization !== 'urm_object' && plan.serialization !== 'none') return false;
  // A frozen initial-state projection is either absent (policy not recorded)
  // or a typed object with a boolean; anything else cannot be shown truthfully.
  if (
    plan.initial_account_state !== undefined &&
    plan.initial_account_state !== null &&
    (typeof plan.initial_account_state !== 'object' ||
      Array.isArray(plan.initial_account_state) ||
      typeof (plan.initial_account_state as Record<string, unknown>).enabled !== 'boolean')
  )
    return false;
  if (
    !Array.isArray(plan.allowed_attributes) ||
    !plan.allowed_attributes.every((attribute: unknown) => typeof attribute === 'string')
  )
    return false;
  if (
    !plan.preconditions ||
    typeof plan.preconditions !== 'object' ||
    Array.isArray(plan.preconditions)
  )
    return false;
  const preconditions = plan.preconditions as Record<string, unknown>;
  if (
    preconditions.version !== undefined &&
    preconditions.version !== null &&
    typeof preconditions.version !== 'string'
  )
    return false;
  if (
    preconditions.expectations !== undefined &&
    (!preconditions.expectations ||
      typeof preconditions.expectations !== 'object' ||
      Array.isArray(preconditions.expectations))
  )
    return false;
  if (
    !Array.isArray(plan.limitations) ||
    !plan.limitations.every((limitation: unknown) => isResourcePlanLimitation(limitation))
  )
    return false;
  return (
    Array.isArray(plan.changes) &&
    plan.changes.every((change: unknown) => {
      if (!change || typeof change !== 'object' || Array.isArray(change)) return false;
      const entry = change as Record<string, unknown>;
      return (
        typeof entry.attribute === 'string' &&
        typeof entry.redacted === 'boolean' &&
        'before' in entry &&
        'after' in entry
      );
    })
  );
}

export interface ResourcePlanIntent {
  operation: ResourceOperationSpec;
  targets: readonly ResourceTarget[];
}

type InitialAccountState = 'enabled' | 'disabled' | 'unrecorded';

/**
 * The plan's frozen projection of the provider's initial-state policy. An old
 * plan serialized before the policy existed has no value: that is "not
 * recorded", never "disabled". The current source configuration is not a
 * substitute, because the source may have changed since the plan was frozen.
 */
function initialAccountState(plan: ResourceOperationPlan): InitialAccountState {
  const state = plan.initial_account_state;
  if (!state || typeof state.enabled !== 'boolean') return 'unrecorded';
  return state.enabled ? 'enabled' : 'disabled';
}

/**
 * Only a planned account Create has an initial-state policy. The plan's own
 * guarantee and the immutable operation descriptor decide it; without a
 * user-creating operation the row stays absent rather than implying state.
 */
function showsInitialAccountState(
  plan: ResourceOperationPlan,
  intent: ResourcePlanIntent,
): boolean {
  return (
    plan.guarantee === 'create' &&
    intent.operation.effect === 'create' &&
    intent.targets.length > 0 &&
    intent.targets.every((target) => target.ref.resource_type === 'user')
  );
}

function accountStateLabel(state: InitialAccountState): MessageKey {
  switch (state) {
    case 'enabled':
      return 'batchInitialAccountStateEnabled';
    case 'disabled':
      return 'batchInitialAccountStateDisabled';
    default:
      return 'batchInitialAccountStateUnrecorded';
  }
}

type BatchCountStatus = 'succeeded' | 'failed' | 'unknown' | 'pending';

function batchCountLabel(status: BatchCountStatus): MessageKey {
  switch (status) {
    case 'succeeded':
      return 'batchSucceeded';
    case 'failed':
      return 'batchFailed';
    case 'unknown':
      return 'batchUnknown';
    default:
      return 'batchPending';
  }
}

/** Row tone: a denied admission, a planning failure or a failed attempt comes first. */
function attemptTone(
  member: ResourceBatchRoundMember | undefined,
  attempt: ResourceBatchAttempt | undefined,
): Tone {
  if (
    member?.admission === 'denied' ||
    attempt?.planning_failure ||
    attempt?.ticket?.status === 'failed'
  )
    return 'danger';
  if (attempt?.ticket?.status === 'unknown') return 'warn';
  if (attempt?.ticket?.status === 'succeeded') return 'ok';
  return 'neutral';
}

function attemptLabel(
  t: ReturnType<typeof useText>,
  member: ResourceBatchRoundMember | undefined,
  attempt: ResourceBatchAttempt | undefined,
): string {
  if (member?.admission === 'denied') return t('batchDenied');
  if (attempt?.planning_failure) return t('batchPlanningFailed');
  return attempt?.ticket?.status ?? t('batchPending');
}

function ticketErrorKey(code: string): MessageKey {
  switch (code) {
    case 'timeout':
      return 'batchReasonTimeout';
    case 'effect_unknown':
      return 'batchReasonEffectUnknown';
    case 'permission_denied':
      return 'batchReasonPermission';
    case 'identity_mismatch':
      return 'batchReasonIdentity';
    case 'conflict':
      return 'batchReasonConflict';
    default:
      return 'batchReasonOther';
  }
}

function targetIdentity(target: ResourceTarget, collection: string): string {
  return target.kind === 'object'
    ? `${target.ref.source_id} · ${target.ref.resource_type} · ${target.ref.external_id}`
    : `${target.ref.source_id} · ${target.ref.resource_type} · ${collection}`;
}

/**
 * One plan renderer for a single operation and a batch. The plan itself has no
 * operation or effect, so every caller passes the public descriptor and target:
 * a destructive action stays visible even when its change list is empty.
 */
export function PlanMetadata({
  plan,
  intent,
}: Readonly<{ plan: ResourceOperationPlan; intent: ResourcePlanIntent }>) {
  const t = useText();
  const guarantee = {
    backend_atomic: t('batchGuaranteeAtomic'),
    observed_write: t('batchGuaranteeObservedWrite'),
    observed_precondition: t('batchGuaranteeObserved'),
    create: t('batchGuaranteeCreate'),
    read_only: t('batchGuaranteeRead'),
    access_owner: t('batchGuaranteeAccess'),
  }[plan.guarantee];
  const destructive = intent.operation.effect === 'destructive';
  const state = initialAccountState(plan);
  return (
    <div className="flex flex-col gap-1 text-sm">
      <p>
        {t('resourceOperation')}: {intent.operation.name} ({intent.operation.action})
      </p>
      <p>
        {t('resourceOperationEffect')}: {intent.operation.effect}
      </p>
      {destructive ? (
        <p role="alert" className="text-sm text-danger">
          {t('resourceOperationDestructive')}
        </p>
      ) : null}
      <p>
        {t('batchGuarantee')}: {guarantee} ({plan.guarantee})
      </p>
      {showsInitialAccountState(plan, intent) ? (
        <p>
          {t('batchInitialAccountState')}: {t(accountStateLabel(state))}
        </p>
      ) : null}
      <div>
        {t('resourceOperationTargetIdentity')}:
        {intent.targets.map((target) => (
          <p className="break-words [overflow-wrap:anywhere]" key={JSON.stringify(target)}>
            {targetIdentity(target, t('batchCollection'))}
          </p>
        ))}
      </div>
      <p>
        {t('batchSerialization')}: {plan.serialization}
      </p>
      {plan.serialization === 'urm_object' && <p>{t('batchUrmSerialization')}</p>}
      {plan.serialization === 'none' && <p>{t('batchNoSerialization')}</p>}
      <p>
        {t('batchLimitations')}: <ResourcePlanLimitations limitations={plan.limitations} />
      </p>
    </div>
  );
}

export function PlanChanges({ plan }: Readonly<{ plan: ResourceOperationPlan }>) {
  const t = useText();
  return (
    <>
      {plan.changes.map((change) => (
        <div key={change.attribute}>
          {change.attribute}:{' '}
          {change.redacted
            ? t('batchRedacted')
            : `${display(change.before)} → ${display(change.after)}`}
        </div>
      ))}
    </>
  );
}

function identity(item: ResourceBatchSelection): string {
  return JSON.stringify(item, (_key, value: unknown) => {
    if (value && typeof value === 'object' && !Array.isArray(value)) {
      return Object.fromEntries(Object.entries(value).sort(([a], [b]) => a.localeCompare(b)));
    }
    return value;
  });
}

function selectionKeys(items: readonly ResourceBatchSelection[]): string[] {
  const counts = new Map<string, number>();
  return items.map((item) => {
    const key = identity(item);
    const count = counts.get(key) ?? 0;
    counts.set(key, count + 1);
    return `${String(count)}:${key}`;
  });
}

function targetLabel(target: ResourceTarget, collection: string): string {
  return `${target.ref.resource_type} · ${target.kind === 'object' ? target.ref.external_id : collection}`;
}

interface RoundEntry {
  member: ResourceBatchRoundMember;
  item: ResourceBatchItem | undefined;
  attempt: ResourceBatchAttempt | undefined;
}

interface PlanGroup {
  plan: ResourceOperationPlan;
  operation: ResourceOperationSpec;
  labels: string[];
  targets: ResourceTarget[];
}

/** Every visible round member must have a descriptor and a valid plan to confirm. */
function plansValid(types: readonly ResourceTypeSpec[], entries: readonly RoundEntry[]): boolean {
  return entries.every(({ item, attempt }) => {
    if (!item) return false;
    if (attempt?.planning_failure && attempt.operation_id === null && attempt.ticket === null)
      return true;
    if (!attempt?.ticket || !validPlan(attempt.ticket.plan)) return false;
    // Without the descriptor the effect is unknown; never confirm a plan whose
    // destructiveness cannot be shown.
    return (
      findResourceOperation(types, item.target.ref.resource_type, item.operation) !== undefined
    );
  });
}

/** Pending round members grouped by the plan facts the confirmation must show. */
function planGroups(
  types: readonly ResourceTypeSpec[],
  entries: readonly RoundEntry[],
  collection: string,
): Map<string, PlanGroup> {
  const groups = new Map<string, PlanGroup>();
  for (const { item, attempt } of entries) {
    if (!item || !attempt?.ticket || !validPlan(attempt.ticket.plan)) continue;
    const operation = findResourceOperation(types, item.target.ref.resource_type, item.operation);
    if (!operation) continue;
    const plan = attempt.ticket.plan;
    const groupKey = JSON.stringify([
      plan.guarantee,
      plan.serialization,
      [...plan.limitations].sort((left, right) => left.localeCompare(right)),
      initialAccountState(plan),
      operation.name,
      operation.action,
      operation.effect,
    ]);
    const label = `${targetLabel(item.target, collection)} · ${item.operation}`;
    const group = groups.get(groupKey);
    if (group) {
      group.labels.push(label);
      group.targets.push(item.target);
    } else groups.set(groupKey, { plan, operation, labels: [label], targets: [item.target] });
  }
  return groups;
}

async function readBatch(sourceName: string, id: string | null, sourceId: string) {
  if (!id) throw new Error('Missing batch ID');
  const result = await api.getResourceBatch(sourceName, id);
  if (result.id !== id || result.source_id !== sourceId)
    throw new ApiError(409, '', 'identity_mismatch');
  return result;
}

type RetryStep =
  { kind: 'item'; value: ResourceBatchRetryItem } | { kind: 'blocked' } | { kind: 'abort' };

/** One retry candidate: reuse the plan, prepare a replacement, or refuse. */
async function retryStep(
  batch: ResourceBatchTicket,
  item: ResourceBatchItem,
  prepareRetry: Props['prepareRetry'],
  sourceId: string,
): Promise<RetryStep> {
  const kind = retryKind(batch, item);
  if (kind === 'reuse') return { kind: 'item', value: { item_id: item.id } };
  if (kind !== 'prepare' || !prepareRetry) return { kind: 'abort' };
  const replacement = await prepareRetry(item);
  if (!replacement) return { kind: 'abort' };
  if (
    latest(item)?.ticket?.status === 'planned' &&
    !replacement.replacement_operation_id &&
    !replacement.planning
  )
    return { kind: 'blocked' };
  if (replacement.planning && replacement.planning.request.target.ref.source_id !== sourceId)
    return { kind: 'blocked' };
  return { kind: 'item', value: { ...replacement, item_id: item.id } };
}

async function runRetryPlan({
  batch,
  safe,
  busy,
  retryAllowed,
  retryInput,
  retrySelected,
  prepareRetry,
  sourceId,
  isMounted,
  onPrepare,
  onBlocked,
  onPlan,
}: Readonly<{
  batch: ResourceBatchTicket | undefined;
  safe: boolean;
  busy: boolean;
  retryAllowed: boolean;
  retryInput: RetryInput | null;
  retrySelected: ReadonlySet<string>;
  prepareRetry: Props['prepareRetry'];
  sourceId: string;
  isMounted: () => boolean;
  onPrepare: (preparing: boolean) => void;
  onBlocked: () => void;
  onPlan: (input: RetryInput) => void;
}>): Promise<void> {
  if (!batch || !safe || busy || !retryAllowed) return;
  if (retryInput) {
    onPlan(retryInput);
    return;
  }
  onPrepare(true);
  try {
    const items: ResourceBatchRetryItem[] = [];
    for (const item of batch.items.filter((row) => retrySelected.has(row.id))) {
      const step = await retryStep(batch, item, prepareRetry, sourceId);
      if (step.kind === 'abort') return;
      if (!isMounted()) return;
      if (step.kind === 'blocked') {
        onBlocked();
        return;
      }
      items.push(step.value);
    }
    if (!items.length) return;
    onPlan({ revision: batch.revision, idempotency_key: crypto.randomUUID(), items });
  } catch {
    onBlocked();
  } finally {
    onPrepare(false);
  }
}

function BatchItemStatus({
  member,
  attempt,
}: Readonly<{
  member: ResourceBatchRoundMember | undefined;
  attempt: ResourceBatchAttempt | undefined;
}>) {
  const t = useText();
  return <Pill tone={attemptTone(member, attempt)}>{attemptLabel(t, member, attempt)}</Pill>;
}

function ItemPlanDetails({
  attempt,
  operation,
  target,
}: Readonly<{
  attempt: ResourceBatchAttempt | undefined;
  operation: ResourceOperationSpec | undefined;
  target: ResourceTarget;
}>) {
  const t = useText();
  const ticket = attempt?.ticket;
  if (!ticket || !validPlan(ticket.plan)) return null;
  return (
    <>
      {operation ? (
        <PlanMetadata plan={ticket.plan} intent={{ operation, targets: [target] }} />
      ) : (
        <p role="alert">{t('resourceOperationDescriptorMissing')}</p>
      )}
      <PlanChanges plan={ticket.plan} />
    </>
  );
}

function BatchItemRow({
  item,
  batch,
  types,
  sourceName,
  sourceId,
  retryAllowed,
  safe,
  busy,
  retryInput,
  prepareRetry,
  retrySelected,
  onToggleRetry,
  onOpenOperation,
}: Readonly<{
  item: ResourceBatchItem;
  batch: ResourceBatchTicket;
  types: readonly ResourceTypeSpec[];
  sourceName: string;
  sourceId: string;
  retryAllowed: boolean;
  safe: boolean;
  busy: boolean;
  retryInput: RetryInput | null;
  prepareRetry: Props['prepareRetry'];
  retrySelected: ReadonlySet<string>;
  onToggleRetry: (itemId: string, checked: boolean) => void;
  onOpenOperation: ((operationId: string) => void) | undefined;
}>) {
  const t = useText();
  const attempt = latest(item);
  const member = admission(batch, item);
  const kind = retryKind(batch, item);
  const operation = findResourceOperation(types, item.target.ref.resource_type, item.operation);
  const operationId = attempt?.operation_id;
  return (
    <div className="flex flex-col gap-2 border-t border-border py-2">
      <div className="flex items-center gap-2">
        {kind ? (
          <Checkbox
            aria-label={`${t('batchRetry')} ${String(item.ordinal + 1)} · ${sourceName} · ${sourceId} · ${targetLabel(item.target, t('batchCollection'))} · ${item.operation}`}
            checked={retrySelected.has(item.id)}
            disabled={
              !retryAllowed ||
              !safe ||
              busy ||
              !!retryInput ||
              (kind === 'prepare' && !prepareRetry)
            }
            onCheckedChange={(value) => {
              onToggleRetry(item.id, value === true);
            }}
          />
        ) : null}
        <strong>
          {item.ordinal + 1}. {targetLabel(item.target, t('batchCollection'))} · {item.operation}
        </strong>
        <BatchItemStatus member={member} attempt={attempt} />
      </div>
      {kind === 'prepare' && !prepareRetry ? <p>{t('batchRetryUnavailable')}</p> : null}
      {operationId ? (
        <div>
          {operationId}{' '}
          {onOpenOperation ? (
            <Button
              variant="outline"
              onClick={() => {
                onOpenOperation(operationId);
              }}
            >
              {t('batchOpenOperation')}
            </Button>
          ) : null}
        </div>
      ) : null}
      {attempt?.ticket?.error ? <p>{t(ticketErrorKey(attempt.ticket.error.code))}</p> : null}
      <Disclosure title={t('batchPlanDetails')}>
        <ItemPlanDetails attempt={attempt} operation={operation} target={item.target} />
      </Disclosure>
      <Disclosure title={t('batchHistory')}>
        {item.attempts.map((entry) => (
          <div key={entry.id}>
            {entry.ordinal} · {entry.operation_id ?? '—'} ·{' '}
            {entry.planning_failure
              ? t('batchPlanningFailed')
              : (entry.ticket?.status ?? t('batchPending'))}
          </div>
        ))}
      </Disclosure>
    </div>
  );
}

export function ResourceBatchPanel(props: Readonly<Props>) {
  return (
    <BatchSession
      key={JSON.stringify([props.sourceName, props.sourceId, props.batchId ?? null])}
      {...props}
    />
  );
}

function BatchSession({
  sourceName,
  sourceId,
  types,
  selection = EMPTY,
  batchId,
  onBatchIdChange,
  prepareRetry,
  onOpenOperation,
}: Readonly<Props>) {
  const t = useText();
  const { can } = useSession();
  const client = useQueryClient();
  const [localId, setLocalId] = useState<string | null>(null);
  const id = batchId ?? localId;
  const key = ['resource-batch', sourceName, id] as const;
  const [deselected, setDeselected] = useState<Set<string>>(() => new Set());
  const [retrySelected, setRetrySelected] = useState<Set<string>>(() => new Set());
  const [concurrency, setConcurrency] = useState('1');
  const [createInput, setCreateInput] = useState<CreateInput | null>(null);
  const [retryInput, setRetryInput] = useState<RetryInput | null>(null);
  const [blocked, setBlocked] = useState(false);
  const [createForbidden, setCreateForbidden] = useState(false);
  const [retryDefinitive, setRetryDefinitive] = useState(false);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [preparing, setPreparing] = useState(false);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const query = useQuery({
    queryKey: key,
    queryFn: () => readBatch(sourceName, id, sourceId),
    enabled: !!id && can('sources.manage'),
    retry: false,
  });
  const batch = query.data;
  const currentRound = batch?.rounds.at(-1);
  const roundEntries =
    currentRound?.members
      .filter((member) => member.admission === 'pending')
      .map((member) => {
        const item = batch?.items.find((row) => row.id === member.item_id);
        return {
          member,
          item,
          attempt: item?.attempts.find((entry) => entry.id === member.attempt_id),
        };
      }) ?? [];
  const metadataValid = batch !== undefined && plansValid(types, roundEntries);
  const groups = planGroups(types, roundEntries, t('batchCollection'));
  const retryAllowed = currentRound?.state === 'stopped' || currentRound?.state === 'completed';
  const available = can('sources.manage');
  const safe = available && !blocked && !query.isError && !query.isFetching;
  const update = (result: ResourceBatchTicket) => {
    if (!mounted.current) return;
    client.setQueryData(['resource-batch', sourceName, result.id], result);
    setLocalId(result.id);
    onBatchIdChange?.(result.id);
    setBlocked(false);
  };
  const create = useMutation({
    mutationFn: (input: CreateInput) => api.createResourceBatch(sourceName, input),
    retry: false,
    onSuccess: (result) => {
      update(result);
      setCreateInput(null);
    },
    onError: (error) => {
      setBlocked(true);
      if (error instanceof ApiError && error.status >= 400 && error.status < 500)
        setCreateForbidden(true);
    },
  });
  const action = useMutation({
    mutationFn: ({
      kind,
      revision,
      round_id,
    }: {
      kind: 'confirm' | 'stop';
      revision: number;
      round_id: string;
    }) => {
      if (!id) throw new Error('Missing batch ID');
      return kind === 'confirm'
        ? api.confirmResourceBatch(sourceName, id, { revision, round_id })
        : api.stopResourceBatch(sourceName, id, { revision, round_id });
    },
    retry: false,
    onSuccess: update,
    onError: () => {
      setBlocked(true);
    },
  });
  const retry = useMutation({
    mutationFn: (input: RetryInput) => {
      if (!id) throw new Error('Missing batch ID');
      return api.retryResourceBatch(sourceName, id, input);
    },
    retry: false,
    onSuccess: (result) => {
      update(result);
      setRetryInput(null);
      setRetrySelected(new Set());
    },
    onError: (error) => {
      setBlocked(true);
      setRetryDefinitive(error instanceof ApiError && error.status >= 400 && error.status < 500);
    },
  });
  const busy = create.isPending || action.isPending || retry.isPending || preparing;
  const visibleSelection = createInput?.items ?? selection;
  const keys = selectionKeys(selection);
  const visibleKeys = createInput ? selectionKeys(createInput.items) : keys;
  const chosen =
    createInput?.items ?? selection.filter((_, index) => !deselected.has(keys[index] ?? ''));
  const wrongSource = chosen.some((item) => targetOf(item).ref.source_id !== sourceId);
  const valid =
    chosen.length >= 1 &&
    chosen.length <= 128 &&
    Number.isInteger(Number(concurrency)) &&
    Number(concurrency) >= 1 &&
    Number(concurrency) <= 10;
  const toggle = <T,>(
    set: React.Dispatch<React.SetStateAction<Set<T>>>,
    value: T,
    checked: boolean,
  ) => {
    set((old) => {
      const next = new Set(old);
      if (checked) next.add(value);
      else next.delete(value);
      return next;
    });
  };
  const plan = () => {
    if (!available || createForbidden || busy || (!createInput && (!valid || wrongSource))) return;
    const input = createInput ?? {
      idempotency_key: crypto.randomUUID(),
      concurrency: Number(concurrency),
      items: structuredClone(chosen),
    };
    setCreateInput(input);
    create.mutate(input);
  };
  const planRetry = () =>
    runRetryPlan({
      batch,
      safe,
      busy,
      retryAllowed,
      retryInput,
      retrySelected,
      prepareRetry,
      sourceId,
      isMounted: () => mounted.current,
      onPrepare: setPreparing,
      onBlocked: () => {
        setBlocked(true);
      },
      onPlan: (input) => {
        setRetryInput(input);
        retry.mutate(input);
      },
    });
  const refresh = async () => {
    const result = await query.refetch();
    if (result.isSuccess) {
      setBlocked(false);
      if (retryDefinitive) {
        setRetryInput(null);
        setRetryDefinitive(false);
      }
    }
  };

  return (
    <Panel ariaLabel={t('batchTitle')}>
      <PanelHeader title={t('batchTitle')} />
      <p className="text-sm text-muted-foreground">
        {sourceName} · {sourceId}
      </p>
      {!id && (
        <div className="flex flex-col gap-2">
          {visibleSelection.map((item, index) => (
            <label key={visibleKeys[index]} className="flex items-center gap-2">
              <Checkbox
                aria-label={`${sourceName} · ${sourceId} · ${targetLabel(targetOf(item), t('batchCollection'))} · ${item.kind === 'ticket' ? item.operation : item.request.operation}`}
                checked={!!createInput || !deselected.has(visibleKeys[index] ?? '')}
                disabled={!!createInput || busy}
                onCheckedChange={(value) => {
                  const key = visibleKeys[index];
                  if (key) toggle(setDeselected, key, value !== true);
                }}
              />
              {index + 1}. {targetLabel(targetOf(item), t('batchCollection'))} ·{' '}
              {item.kind === 'ticket' ? item.operation : item.request.operation}
            </label>
          ))}
          <label className="flex items-center gap-2">
            {t('batchConcurrency')}
            <Input
              type="number"
              min={1}
              max={10}
              step={1}
              value={concurrency}
              disabled={!!createInput || busy}
              onChange={(event) => {
                setConcurrency(event.target.value);
              }}
            />
          </label>
          {!valid && <p>{t('batchInvalid')}</p>}
          {wrongSource && <p role="alert">{t('batchWrongSource')}</p>}
          <Button
            disabled={
              !available || createForbidden || busy || (!createInput && (!valid || wrongSource))
            }
            onClick={plan}
          >
            {t('batchPlan')}
          </Button>
          {createForbidden && (
            <Button
              variant="outline"
              disabled={busy}
              onClick={() => {
                setCreateInput(null);
                setCreateForbidden(false);
                setBlocked(false);
              }}
            >
              {t('batchNewPlan')}
            </Button>
          )}
        </div>
      )}
      {id && (
        <div className="flex flex-col gap-2">
          <Button variant="outline" disabled={query.isFetching} onClick={() => void refresh()}>
            {t('batchRefresh')}
          </Button>
          {query.isLoading && <p>{t('batchLoading')}</p>}
          {batch?.source_id === sourceId && (
            <>
              <p>
                {t('batchConcurrency')}: {batch.concurrency}
              </p>
              {currentRound && (
                <p>
                  {t('batchRound')}: {currentRound.state}
                </p>
              )}
              <p>
                {(['succeeded', 'failed', 'unknown', 'pending'] as const).map((status) => {
                  const count = batch.items.filter((item) => {
                    const attempt = latest(item);
                    const member = admission(batch, item);
                    if (status === 'pending')
                      return (
                        !attempt?.planning_failure &&
                        member?.admission !== 'denied' &&
                        !['succeeded', 'failed', 'unknown'].includes(attempt?.ticket?.status ?? '')
                      );
                    if (status === 'failed')
                      return (
                        !!attempt?.planning_failure ||
                        member?.admission === 'denied' ||
                        attempt?.ticket?.status === 'failed'
                      );
                    if (attempt?.planning_failure || member?.admission === 'denied') return false;
                    return attempt?.ticket?.status === status;
                  }).length;
                  return (
                    <span key={status} className="mr-2">
                      {t(batchCountLabel(status))}: {count}
                    </span>
                  );
                })}
              </p>
              {!metadataValid && <p role="alert">{t('batchPlanInvalid')}</p>}
              <div className="flex flex-wrap gap-2">
                {currentRound?.state === 'planned' && (
                  <Button
                    disabled={!metadataValid || !safe || !can('runs.start') || busy}
                    onClick={() => {
                      setConfirmOpen(true);
                    }}
                  >
                    {t('batchConfirm')}
                  </Button>
                )}
                {currentRound?.state === 'confirmed' && (
                  <Button
                    disabled={!safe || busy}
                    onClick={() => {
                      action.mutate({
                        kind: 'stop',
                        revision: batch.revision,
                        round_id: currentRound.id,
                      });
                    }}
                  >
                    {t('batchStop')}
                  </Button>
                )}
                <Button
                  variant="outline"
                  disabled={!retryAllowed || !safe || busy || (!retryInput && !retrySelected.size)}
                  onClick={() => void planRetry()}
                >
                  {t('batchRetry')}
                </Button>
              </div>
              <p>{t('batchStopNote')}</p>
              {batch.items.map((item) => (
                <BatchItemRow
                  key={item.id}
                  item={item}
                  batch={batch}
                  types={types}
                  sourceName={sourceName}
                  sourceId={sourceId}
                  retryAllowed={retryAllowed}
                  safe={safe}
                  busy={busy}
                  retryInput={retryInput}
                  prepareRetry={prepareRetry}
                  retrySelected={retrySelected}
                  onToggleRetry={(itemId, checked) => {
                    toggle(setRetrySelected, itemId, checked);
                  }}
                  onOpenOperation={onOpenOperation}
                />
              ))}
              <Dialog open={confirmOpen} onOpenChange={setConfirmOpen}>
                <DialogContent>
                  <DialogTitle>{t('batchConfirmPrompt')}</DialogTitle>
                  <p>{t('batchConfirmLimitations')}</p>
                  <p className="break-words [overflow-wrap:anywhere]">
                    {sourceName} · {sourceId}
                  </p>
                  <div className="flex max-h-[45dvh] flex-col gap-2 overflow-y-auto [overflow-wrap:anywhere]">
                    {Array.from(groups.entries()).map(([groupKey, group]) => (
                      <div key={groupKey}>
                        <strong>
                          {group.labels.length}: {group.labels.join(', ')}
                        </strong>
                        <PlanMetadata
                          plan={group.plan}
                          intent={{ operation: group.operation, targets: group.targets }}
                        />
                      </div>
                    ))}
                    {roundEntries
                      .filter(
                        ({ attempt }) =>
                          attempt?.planning_failure && !attempt.operation_id && !attempt.ticket,
                      )
                      .map(({ member, item }) => (
                        <p key={member.attempt_id}>
                          {item && targetLabel(item.target, t('batchCollection'))}:{' '}
                          {t('batchPlanningFailed')}
                        </p>
                      ))}
                  </div>
                  <Button
                    disabled={
                      !metadataValid ||
                      !safe ||
                      !can('runs.start') ||
                      busy ||
                      currentRound?.state !== 'planned'
                    }
                    onClick={() => {
                      if (currentRound)
                        action.mutate({
                          kind: 'confirm',
                          revision: batch.revision,
                          round_id: currentRound.id,
                        });
                      setConfirmOpen(false);
                    }}
                  >
                    {t('batchConfirm')}
                  </Button>
                  <Button
                    variant="outline"
                    onClick={() => {
                      setConfirmOpen(false);
                    }}
                  >
                    {t('batchCancel')}
                  </Button>
                </DialogContent>
              </Dialog>
            </>
          )}
          {batch && batch.source_id !== sourceId && <p role="alert">{t('batchWrongSource')}</p>}
        </div>
      )}
      {(blocked || query.isError) && <p role="alert">{t('batchError')}</p>}
    </Panel>
  );
}
