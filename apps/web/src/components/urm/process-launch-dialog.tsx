import { useLayoutEffect, useRef, useState } from 'react';
import { z } from 'zod';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Link, useNavigate } from '@tanstack/react-router';
import { Clock, FlaskConical, LoaderCircle, Play } from 'lucide-react';
import { toast } from 'sonner';
import {
  api,
  ApiError,
  type Permission,
  type PreflightIssue,
  type RunDetail,
  type RunForm,
  type ResourceRef,
  type Schedule,
} from '@/api';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { SchemaForm, type FormRuntimeState } from '@/components/forms/schema-form';
import {
  initialFormValues,
  normalizedSchema,
  registryField,
  type RegistryKind,
  safeFormLiteral,
  schemaObject,
  supportsSchema,
  type JsonObject,
} from '@/components/forms/schema-model';
import {
  formFieldTitle,
  launchFormAnswers,
  launchFormFields,
  missingFormFields,
} from '@/components/forms/launch-form-model';
import { useText, type MessageKey } from '@/i18n/messages';
import { useLanguage } from '@/i18n/context';
import { formatInterval } from '@/lib/format';
import { runStatusLabel } from '@/lib/vocabulary';
import { useSession } from '@/hooks/use-session';
import { track } from '@/telemetry/client';
import { ConfirmDangerous } from './confirm-dangerous';
import { ErrorState, NoPermission, SkeletonRows } from './states';
import { ProcessRevokeDialog } from './process-revoke-dialog';
import adoptTemplate from '../../../../../templates/access-adopt.json';
import revokeTemplate from '../../../../../templates/access-revoke.json';
import removeObservedTemplate from '../../../../../templates/access-remove-observed.json';

type LaunchIntent = { kind: 'run' } | { kind: 'schedule'; everySeconds: number };
const resourceContract = z
  .object({
    accepts: z
      .array(
        z.object({ provider_kind: z.string().min(1), resource_type: z.string().min(1) }).strict(),
      )
      .min(1),
    bindings: z
      .object({
        source_id: z.string().min(1),
        resource_type: z.string().min(1),
        external_id: z.string().min(1),
      })
      .strict(),
    plan_nodes: z.array(z.string().min(1)),
  })
  .strict();
export type LaunchContext =
  | { kind: RegistryKind; id: string; label: string }
  | { kind: 'resource'; ref: ResourceRef; observation_id: string; label: string };

interface LaunchDialogProps {
  name: string;
  intent: LaunchIntent;
  onOpenChange: (open: boolean) => void;
  onBack?: (() => void) | undefined;
  context?: LaunchContext | undefined;
}

interface LaunchDraft {
  revision: number;
  values: JsonObject;
  contextBound: boolean;
  runtimeState: FormRuntimeState;
}

function publicDraft(schema: RunForm['schema'], values: JsonObject): JsonObject {
  const root = schemaObject(schema);
  const properties = schemaObject(root?.properties) ?? {};
  if (!root) return {};
  return Object.fromEntries(
    Object.entries(values).filter(([name, value]) => {
      const field = schemaObject(properties[name]);
      const resolved = field ? normalizedSchema(field, root) : null;
      const itemSchema = schemaObject(resolved?.items);
      const items = itemSchema ? normalizedSchema(itemSchema, root) : null;
      return (
        resolved &&
        resolved.writeOnly !== true &&
        resolved.format !== 'password' &&
        resolved.format !== 'urm-secret-ref' &&
        (resolved.type !== 'array' || items !== null) &&
        items?.writeOnly !== true &&
        items?.format !== 'password' &&
        items?.format !== 'urm-secret-ref' &&
        safeFormLiteral(value)
      );
    }),
  );
}

function contextTargets(schema: RunForm['schema'], kind?: RegistryKind) {
  const properties = schemaObject(schemaObject(schema)?.properties) ?? {};
  return Object.entries(properties).filter(([, value]) => registryField(value)?.kind === kind);
}

function contextValues(
  schema: RunForm['schema'],
  context?: LaunchContext,
  form?: RunForm,
): JsonObject {
  const values = initialFormValues(schema);
  const parsed = resourceContract.safeParse(form?.resource_context);
  if (context?.kind === 'resource' && parsed.success) {
    const bindings = parsed.data.bindings;
    values[bindings.source_id] = context.ref.source_id;
    values[bindings.resource_type] = context.ref.resource_type;
    values[bindings.external_id] = context.ref.external_id;
    return values;
  }
  if (!context || context.kind === 'resource' || !context.id) return values;
  const targets = contextTargets(schema, context.kind);
  const target = targets[0];
  if (targets.length === 1 && target) {
    const [name, field] = target;
    values[name] = schemaObject(field)?.type === 'array' ? [context.id] : context.id;
  }
  return values;
}

function LaunchHeading({ name, intent }: Readonly<{ name: string; intent: LaunchIntent }>) {
  const t = useText();
  return (
    <DialogHeader>
      <DialogTitle>
        {t(intent.kind === 'run' ? 'processRunDialogTitle' : 'processScheduleDialogTitle', {
          name,
        })}
      </DialogTitle>
      <DialogDescription>
        {intent.kind === 'run'
          ? t('processRunDialogDescription')
          : t('processScheduleDialogDescription', {
              interval: formatInterval(intent.everySeconds),
            })}
      </DialogDescription>
    </DialogHeader>
  );
}

function focusMissingAnswer(form: HTMLFormElement | null, name: string | undefined): boolean {
  if (name === undefined) return false;
  const controls = form?.querySelectorAll<HTMLElement>('[data-form-field]');
  const first = [...(controls ?? [])].find((control) => control.dataset.formField === name);
  first?.focus();
  return true;
}

function DryRunResult({
  detail,
  canRead,
  onOpen,
}: Readonly<{ detail: RunDetail | null; canRead: boolean; onOpen: () => void }>) {
  const t = useText();
  const { language } = useLanguage();
  if (!detail) return null;
  return (
    <section className="flex min-w-0 flex-col gap-2 border-t border-border pt-4">
      <p className="text-xs text-muted-foreground">
        {t('processDryRunResult', { status: runStatusLabel(detail.run.status, language) })}
      </p>
      {canRead ? (
        <Button asChild variant="outline" size="sm" className="w-fit">
          <Link to="/runs/$id" params={{ id: detail.run.id }} onClick={onOpen}>
            {t('openRun')}
          </Link>
        </Button>
      ) : null}
    </section>
  );
}

type LaunchAnswers = ReturnType<typeof launchFormAnswers>;
type LaunchBinding = z.infer<typeof resourceContract>['bindings'];
type ResourceInput = NonNullable<Parameters<typeof api.runTemplate>[3]>;

/** Person wording where a registry context is a person, object wording otherwise. */
function contextChoice(kind: RegistryKind, person: string, object: string): string {
  return kind === 'person' ? person : object;
}

function firstStep(intent: LaunchIntent): 'dry' | 'launch' {
  return intent.kind === 'schedule' ? 'launch' : 'dry';
}

function intentKey(intent: LaunchIntent, run: MessageKey, schedule: MessageKey): MessageKey {
  return intent.kind === 'run' ? run : schedule;
}

function bindingFieldsValid(
  properties: Readonly<Record<string, unknown>>,
  root: JsonObject | null,
  names: readonly string[],
): boolean {
  return names.every((name) => {
    const field = schemaObject(properties[name]);
    const resolved = field && root ? normalizedSchema(field, root) : null;
    return (
      resolved?.type === 'string' &&
      resolved.writeOnly !== true &&
      resolved.format !== 'password' &&
      resolved.format !== 'urm-secret-ref'
    );
  });
}

function resourcePinned(
  form: RunForm,
  context: Extract<LaunchContext, { kind: 'resource' }>,
  binding: LaunchBinding,
  accepted: readonly { resource_type: string }[],
  values: JsonObject,
  intent: LaunchIntent,
  fieldsValid: boolean,
): boolean {
  if (intent.kind !== 'run') return false;
  if (new Set([binding.source_id, binding.resource_type, binding.external_id]).size !== 3)
    return false;
  if (!fieldsValid) return false;
  if (contextTargets(form.schema, 'person').length > 0) return false;
  if (!accepted.some((item) => item.resource_type === context.ref.resource_type)) return false;
  return (
    values[binding.source_id] === context.ref.source_id &&
    values[binding.resource_type] === context.ref.resource_type &&
    values[binding.external_id] === context.ref.external_id
  );
}

/** Request context, pinned bindings and their validity for a resource launch. */
function resourceFacts(
  form: RunForm,
  context: LaunchContext | undefined,
  values: JsonObject,
  intent: LaunchIntent,
) {
  const parsed = resourceContract.safeParse(form.resource_context);
  const resourceInput =
    context?.kind === 'resource'
      ? { ref: context.ref, observation_id: context.observation_id }
      : undefined;
  const binding = context?.kind === 'resource' && parsed.success ? parsed.data.bindings : undefined;
  const names = binding ? [binding.source_id, binding.resource_type, binding.external_id] : [];
  const root = schemaObject(form.schema);
  const properties = schemaObject(root?.properties) ?? {};
  const fieldsValid = bindingFieldsValid(properties, root, names);
  const pinned =
    context?.kind === 'resource' &&
    binding !== undefined &&
    parsed.success &&
    resourcePinned(form, context, binding, parsed.data.accepts, values, intent, fieldsValid);
  const lockedValues =
    binding && context?.kind === 'resource' && fieldsValid && new Set(names).size === 3
      ? {
          [binding.source_id]: context.ref.source_id,
          [binding.resource_type]: context.ref.resource_type,
          [binding.external_id]: context.ref.external_id,
        }
      : undefined;
  return {
    resourceInput,
    fieldsValid,
    resourceValid: context?.kind !== 'resource' || pinned,
    lockedValues,
  };
}

function launchValid(
  supported: boolean,
  context: LaunchContext | undefined,
  hasResourceContract: boolean,
  resourceValid: boolean,
  missingCount: number,
  targetCount: number,
  contextBound: boolean,
): boolean {
  if (!supported || !resourceValid || missingCount > 0) return false;
  if (context?.kind !== 'resource' && hasResourceContract) return false;
  return !context || targetCount <= 1 || contextBound;
}

function requestDryRun(
  name: string,
  answers: LaunchAnswers,
  valid: boolean,
  revision: number,
  resourceInput: ResourceInput | undefined,
) {
  if (!answers || !valid) throw new Error('Launch answers are invalid');
  if (resourceInput) return api.dryRunTemplate(name, answers, revision, resourceInput);
  return api.dryRunTemplate(name, answers, revision);
}

type LaunchResult = Awaited<ReturnType<typeof api.runTemplate>> | Schedule;

function requestLaunch(
  name: string,
  answers: LaunchAnswers,
  valid: boolean,
  revision: number,
  resourceInput: ResourceInput | undefined,
  intent: LaunchIntent,
): Promise<LaunchResult> {
  if (!answers || !valid) throw new Error('Launch answers are invalid');
  if (resourceInput !== undefined && intent.kind === 'schedule')
    throw new Error('Resource context cannot be scheduled');
  if (resourceInput) return api.runTemplate(name, answers, revision, resourceInput);
  if (intent.kind === 'schedule')
    return api.createSchedule(name, {
      every_seconds: intent.everySeconds,
      variables: answers,
      expected_revision: revision,
      enabled: true,
    });
  return api.runTemplate(name, answers, revision);
}

function requestPreflight(
  name: string,
  answers: NonNullable<LaunchAnswers>,
  revision: number,
  resourceInput: ResourceInput | undefined,
) {
  if (resourceInput) return api.preflightTemplate(name, answers, revision, resourceInput);
  return api.preflightTemplate(name, answers, revision);
}

/** One preflight attempt; the cancelled/stale answer never rewrites dialog state. */
async function preflightFlow({
  request,
  current,
  onIssues,
  onConflict,
  onError,
}: Readonly<{
  request: () => ReturnType<typeof api.preflightTemplate>;
  current: () => boolean;
  onIssues: (issues: readonly PreflightIssue[]) => void;
  onConflict: () => void;
  onError: (message: MessageKey) => void;
}>): Promise<boolean> {
  try {
    const result = await request();
    if (!current()) return false;
    onIssues(result.issues);
    return result.valid;
  } catch (error) {
    if (!current()) return false;
    const conflict = error instanceof ApiError && error.status === 409;
    if (conflict) onConflict();
    onError(conflict ? 'processLaunchConflict' : 'apiRequestFailed');
    return false;
  }
}

function preflightMessage(code: string): MessageKey {
  switch (code) {
    case 'account_login':
      return 'launchCheckLoginTaken';
    case 'account_mail':
      return 'launchCheckEmailTaken';
    case 'managed_group_unavailable':
      return 'launchCheckGroupUnavailable';
    default:
      return 'launchCheckFailedTitle';
  }
}

function PreflightIssuesBlock({
  schema,
  issues,
}: Readonly<{ schema: RunForm['schema']; issues: readonly PreflightIssue[] }>) {
  const t = useText();
  if (issues.length === 0) return null;
  return (
    <div
      role="alert"
      className="rounded-md border border-danger/30 bg-danger/5 p-3 text-xs text-danger"
    >
      <p className="font-medium">{t('launchCheckFailedTitle')}</p>
      <ul className="mt-1 space-y-0.5">
        {issues.map((issue) => (
          <li key={`${issue.field}-${issue.code}`}>
            {formFieldTitle(schema, issue.field)}: {t(preflightMessage(issue.code))}
          </li>
        ))}
      </ul>
    </div>
  );
}

function ContextTargetPicker({
  kind,
  contextId,
  targets,
  attempted,
  schema,
  onBind,
}: Readonly<{
  kind: RegistryKind;
  contextId: string;
  targets: ReturnType<typeof contextTargets>;
  attempted: boolean;
  schema: RunForm['schema'];
  onBind: (field: string, value: unknown) => void;
}>) {
  const t = useText();
  return (
    <fieldset className="flex flex-col gap-2">
      <legend>
        {contextChoice(
          kind,
          t('launchContextPickPersonPrompt'),
          t('launchContextPickObjectPrompt'),
        )}
      </legend>
      {attempted ? (
        <p role="alert">
          {contextChoice(
            kind,
            t('launchContextPickPersonError'),
            t('launchContextPickObjectError'),
          )}
        </p>
      ) : null}
      {targets.map(([field, targetSchema]) => (
        <Button
          key={field}
          type="button"
          variant="outline"
          onClick={() => {
            onBind(field, schemaObject(targetSchema)?.type === 'array' ? [contextId] : contextId);
          }}
        >
          {formFieldTitle(schema, field)}
        </Button>
      ))}
    </fieldset>
  );
}

function LaunchButtonsBlock({
  intent,
  pending,
  blocked,
  dryPending,
  onBack,
  onClose,
  onLaunch,
}: Readonly<{
  intent: LaunchIntent;
  pending: boolean;
  blocked: boolean;
  dryPending: boolean;
  onBack?: (() => void) | undefined;
  onClose: () => void;
  onLaunch: () => void;
}>) {
  const t = useText();
  return (
    <DialogFooter className="flex-col sm:flex-wrap">
      {onBack ? (
        <Button type="button" variant="outline" disabled={pending} onClick={onBack}>
          {t('processBackToPicker')}
        </Button>
      ) : null}
      <Button type="button" variant="outline" disabled={pending} onClick={onClose}>
        {t('close')}
      </Button>
      {intent.kind === 'run' ? (
        <>
          <Button type="submit" variant="outline" disabled={blocked}>
            {dryPending ? (
              <LoaderCircle className="size-4 animate-spin" aria-hidden="true" />
            ) : (
              <FlaskConical className="size-4" aria-hidden="true" />
            )}
            {t(dryPending ? 'launchSubmitting' : 'processTrialRun')}
          </Button>
          <Button type="button" disabled={blocked} onClick={onLaunch}>
            <Play className="size-4" aria-hidden="true" />
            {t('processRealRun')}
          </Button>
        </>
      ) : (
        <Button type="submit" disabled={blocked}>
          <Clock className="size-4" aria-hidden="true" />
          {t('processAddSchedule')}
        </Button>
      )}
    </DialogFooter>
  );
}

/** What the chosen context is and whether the published form can accept it. */
function LaunchContextSummary({
  context,
  resourceValid,
}: Readonly<{ context: LaunchContext | undefined; resourceValid: boolean }>) {
  const t = useText();
  if (!context) return null;
  if (context.kind !== 'resource')
    return <p className="text-sm text-muted-foreground">{context.label}</p>;
  return (
    <>
      <p className="text-sm text-muted-foreground">{context.label}</p>
      <details className="break-all text-xs text-muted-foreground">
        <summary className="cursor-pointer">{t('runTechnicalDetails')}</summary>
        {context.ref.source_id} · {context.ref.resource_type} · {context.ref.external_id}
      </details>
      {resourceValid ? null : <p role="alert">{t('resourceContextInvalid')}</p>}
    </>
  );
}

/** A registry context with no compatible field is stated, never silently dropped. */
function MissingContextFieldNotice({
  context,
  targetCount,
}: Readonly<{ context: LaunchContext | undefined; targetCount: number }>) {
  if (!context) return null;
  if (context.kind === 'resource') return null;
  if (targetCount > 0) return null;
  return (
    <output className="block">
      {contextChoice(
        context.kind,
        'В этой форме нет совместимого поля человека; контекст не подставлен.',
        'В этой форме нет совместимого поля для выбранного объекта; контекст не подставлен.',
      )}
    </output>
  );
}

function adoptDisplaySchema(t: ReturnType<typeof useText>) {
  const schema = adoptTemplate.launch_form.schema;
  const { properties } = schema;
  return {
    ...schema,
    properties: {
      ...properties,
      expires_at: { type: properties.expires_at.type, title: t('accessDuration') },
      accept_management: {
        ...properties.accept_management,
        title: t('adoptConsent'),
        description: t('adoptConditions'),
      },
    },
  };
}

function ReadyLaunchDialog({
  name,
  intent,
  form,
  adoption,
  context,
  onOpenChange,
  onBack,
  draft,
  onDraft,
  onClearDraft,
}: Readonly<
  LaunchDialogProps & {
    form: RunForm;
    adoption: boolean;
    draft?: LaunchDraft | undefined;
    onDraft: (draft: LaunchDraft) => void;
    onClearDraft: () => void;
  }
>) {
  const t = useText();
  const { can } = useSession();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const [values, setValues] = useState<JsonObject>(
    () => draft?.values ?? contextValues(form.schema, context, form),
  );
  const [runtimeState, setRuntimeState] = useState<FormRuntimeState>(
    () => draft?.runtimeState ?? {},
  );
  const runtimeRef = useRef(runtimeState);
  const [dryRun, setDryRun] = useState<RunDetail | null>(null);
  const [preflightIssues, setPreflightIssues] = useState<PreflightIssue[]>([]);
  const [confirm, setConfirm] = useState(false);
  const [attempted, setAttempted] = useState(false);
  const [stale, setStale] = useState(false);
  const [preflightPending, setPreflightPending] = useState(false);
  const preflightLock = useRef(false);
  const generation = useRef(0);
  const mounted = useRef(false);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      generation.current += 1;
    };
  }, []);
  const targets = context?.kind === 'resource' ? [] : contextTargets(form.schema, context?.kind);
  const [contextBound, setContextBound] = useState(draft?.contextBound ?? targets.length <= 1);
  const saveValues = (next: JsonObject, bound = contextBound, nextRuntime?: FormRuntimeState) => {
    generation.current += 1;
    if (nextRuntime) {
      runtimeRef.current = nextRuntime;
      setRuntimeState(nextRuntime);
    }
    setValues(next);
    onDraft({
      revision: form.revision,
      values: publicDraft(form.schema, next),
      contextBound: bound,
      runtimeState: runtimeRef.current,
    });
  };
  const nativeForm = useRef<HTMLFormElement>(null);
  const schema = adoption ? adoptDisplaySchema(t) : form.schema;
  const missing = missingFormFields(schema, values);
  const hasFields = launchFormFields(form.schema).length > 0;
  const answers = launchFormAnswers(values, form.schema);
  const supported = supportsSchema(form.schema) && answers !== null;
  const { resourceInput, resourceValid, lockedValues } = resourceFacts(
    form,
    context,
    values,
    intent,
  );
  const valid = launchValid(
    supported,
    context,
    Boolean(form.resource_context),
    resourceValid,
    missing.length,
    targets.length,
    contextBound,
  );
  const validateAnswers = () => {
    setAttempted(true);
    if (focusMissingAnswer(nativeForm.current, missing[0])) return false;
    return valid && nativeForm.current?.reportValidity() === true;
  };
  const dry = useMutation({
    mutationFn: () => requestDryRun(name, answers, valid, form.revision, resourceInput),
    onSuccess: setDryRun,
    onError: (error: ApiError) => {
      if (error.status === 409) setStale(true);
      toast.error(t(error.status === 409 ? 'processLaunchConflict' : 'apiRequestFailed'));
    },
  });
  const launch = useMutation<LaunchResult, ApiError>({
    mutationFn: () => requestLaunch(name, answers, valid, form.revision, resourceInput, intent),
    onSuccess: () => {
      if (intent.kind === 'schedule') {
        toast.success(t('processScheduleAdded'));
        void queryClient.invalidateQueries({ queryKey: ['templates', name, 'schedules'] });
      } else {
        track({ name: 'process_run_started' });
        toast.success(t('processRequestAccepted'));
        void queryClient.invalidateQueries({ queryKey: ['runs'] });
        if (can('runs.read')) void navigate({ to: '/runs' });
      }
      onClearDraft();
      onOpenChange(false);
    },
    onError: (error: ApiError) => {
      if (error.status === 409) {
        setStale(true);
        setConfirm(false);
      }
      toast.error(t(error.status === 409 ? 'processLaunchConflict' : 'apiRequestFailed'));
    },
  });
  const pending = dry.isPending || launch.isPending || preflightPending;
  const runPreflight = async (current: () => boolean): Promise<boolean> => {
    if (!answers || stale) return false;
    return preflightFlow({
      request: () => requestPreflight(name, answers, form.revision, resourceInput),
      current,
      onIssues: (issues) => {
        setPreflightIssues([...issues]);
      },
      onConflict: () => {
        setStale(true);
      },
      onError: (message) => {
        toast.error(t(message));
      },
    });
  };
  const start = async (kind: 'dry' | 'launch') => {
    if (preflightLock.current) return;
    preflightLock.current = true;
    setPreflightPending(true);
    const token = ++generation.current;
    const current = () => mounted.current && generation.current === token;
    try {
      if ((await runPreflight(current)) && current()) {
        if (kind === 'dry') dry.mutate();
        else setConfirm(true);
      }
    } finally {
      preflightLock.current = false;
      if (mounted.current) setPreflightPending(false);
    }
  };
  const changeOpen = (next: boolean) => {
    if (!pending) onOpenChange(next);
  };
  const bindContext = (field: string, value: unknown) => {
    saveValues({ ...values, [field]: value }, true);
    setContextBound(true);
  };
  const submitLaunch = () => {
    if (pending || stale || !validateAnswers()) return;
    void start(firstStep(intent));
  };
  return (
    <>
      <Dialog open={!confirm} onOpenChange={changeOpen}>
        <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-2xl">
          {adoption ? (
            <DialogHeader>
              <DialogTitle>{t('adoptTitle')}</DialogTitle>
              <DialogDescription>{t('adoptIntro')}</DialogDescription>
            </DialogHeader>
          ) : (
            <LaunchHeading name={name} intent={intent} />
          )}
          {stale ? (
            <p role="alert" className="text-sm text-destructive">
              {t('processLaunchConflict')}
            </p>
          ) : null}
          <form
            ref={nativeForm}
            noValidate
            className="flex min-w-0 flex-col gap-4"
            onSubmit={(event) => {
              event.preventDefault();
              submitLaunch();
            }}
          >
            <PreflightIssuesBlock schema={form.schema} issues={preflightIssues} />
            <LaunchContextSummary context={context} resourceValid={resourceValid} />
            <MissingContextFieldNotice context={context} targetCount={targets.length} />
            {context && context.kind !== 'resource' && !contextBound && targets.length > 1 ? (
              <ContextTargetPicker
                kind={context.kind}
                contextId={context.id}
                targets={targets}
                attempted={attempted}
                schema={form.schema}
                onBind={bindContext}
              />
            ) : null}
            {!hasFields ? (
              <p className="text-sm text-muted-foreground">{t('processNoVariables')}</p>
            ) : null}
            <fieldset disabled={pending} className="m-0 min-w-0 border-0 p-0">
              {context?.kind !== 'resource' || resourceValid ? (
                <SchemaForm
                  schema={schema}
                  referenceLabel={context?.kind === 'resource' ? undefined : context}
                  lockedValues={lockedValues}
                  runtimeState={runtimeState}
                  value={values}
                  onChange={(next, nextRuntime) => {
                    if (adoption && next.accept_management === false) {
                      next = { ...next };
                      delete next.accept_management;
                    }
                    saveValues(next, contextBound, nextRuntime);
                    setDryRun(null);
                    setPreflightIssues([]);
                  }}
                  secretNames={[]}
                  secretMode="value"
                  attempted={attempted}
                  fieldAttributes={(path) => {
                    const fieldName = path[0];
                    if (fieldName && preflightIssues.some((issue) => issue.field === fieldName)) {
                      return { 'aria-invalid': true };
                    }
                    return {};
                  }}
                />
              ) : null}
            </fieldset>
            {missing.length && attempted ? (
              <p className="text-xs text-muted-foreground">
                {t('processFillVariables', {
                  fields: missing.map((name) => formFieldTitle(schema, name)).join(', '),
                })}
              </p>
            ) : null}
            <LaunchButtonsBlock
              intent={intent}
              pending={pending}
              blocked={!supported || !resourceValid || pending || stale}
              dryPending={dry.isPending}
              onBack={onBack}
              onClose={() => {
                changeOpen(false);
              }}
              onLaunch={() => {
                if (!pending && validateAnswers()) void start('launch');
              }}
            />
          </form>
          {intent.kind === 'run' ? (
            <DryRunResult
              detail={dryRun}
              canRead={can('runs.read')}
              onOpen={() => {
                changeOpen(false);
              }}
            />
          ) : null}
        </DialogContent>
      </Dialog>
      <ConfirmDangerous
        open={confirm}
        onOpenChange={(next) => {
          if (!pending) setConfirm(next);
        }}
        title={t(intentKey(intent, 'processConfirmRunTitle', 'processConfirmScheduleTitle'))}
        description={t('processConfirmRunDescription', { name: adoption ? t('adoptTitle') : name })}
        confirmWord={t('processConfirmRunWord')}
        confirmLabel={t(intentKey(intent, 'processConfirmRunLabel', 'processAddSchedule'))}
        consequences={[
          t(intentKey(intent, 'processRealRunConsequence', 'processScheduleConsequence')),
        ]}
        pending={launch.isPending}
        onConfirm={() => {
          launch.mutate();
        }}
      />
    </>
  );
}

function launchFormLoadState(error: unknown): 'unavailable' | 'error' | 'loading' {
  if (error instanceof ApiError && error.status === 409) return 'unavailable';
  if (error) return 'error';
  return 'loading';
}

/** A resource-bound launch needs both run and source permission. */
function resourceContextDenied(
  context: LaunchContext | undefined,
  can: (permission: Permission) => boolean,
): boolean {
  if (context?.kind !== 'resource') return false;
  return !can('runs.start') || !can('sources.manage');
}

/** A person context needs a readable, resolvable person before the form may load. */
function contextUnavailable(
  context: LaunchContext | undefined,
  canReadPeople: boolean,
  person: { isError: boolean; data: unknown },
): boolean {
  if (!context || context.kind === 'resource') return false;
  if (!context.id) return true;
  if (context.kind !== 'person') return false;
  if (!canReadPeople) return true;
  return person.isError && !person.data;
}

/** The published form opens once the person context, if any, has been read. */
function personContextResolved(
  context: LaunchContext | undefined,
  person: { data: unknown },
): boolean {
  if (context?.kind !== 'person') return true;
  return Boolean(person.data);
}

/** Person or published form still pending; states why the launch cannot start yet. */
function LaunchLoadPlaceholder({
  contextUnavailable: unavailable,
  personPending,
  error,
  onRetry,
}: Readonly<{
  contextUnavailable: boolean;
  personPending: boolean;
  error: unknown;
  onRetry: () => unknown;
}>) {
  if (unavailable) return <p role="alert">Выбранный человек недоступен.</p>;
  if (personPending) return <SkeletonRows rows={2} />;
  return <LaunchFormLoadStatus error={error} onRetry={onRetry} />;
}

function LaunchFormLoadStatus({
  error,
  onRetry,
}: Readonly<{ error: unknown; onRetry: () => unknown }>) {
  const t = useText();
  const state = launchFormLoadState(error);
  if (state === 'unavailable')
    return (
      <p role="alert" className="text-sm text-muted-foreground">
        {t('launchFormUnavailable')}
      </p>
    );
  if (state === 'error') return <ErrorState error={error} onRetry={onRetry} compact />;
  return <SkeletonRows rows={3} />;
}

function LoadLaunchDialog(
  props: Readonly<
    LaunchDialogProps & {
      draft?: LaunchDraft | undefined;
      onDraft: (draft: LaunchDraft) => void;
      onClearDraft: () => void;
    }
  >,
) {
  const t = useText();
  const { can } = useSession();
  const { name, intent, onOpenChange } = props;
  const resourceDenied = resourceContextDenied(props.context, can);
  const personId = props.context?.kind === 'person' ? props.context.id : undefined;
  const person = useQuery({
    queryKey: ['person', personId],
    queryFn: () => api.getPerson(personId ?? ''),
    enabled: Boolean(personId) && can('people.read'),
    staleTime: Infinity,
    retry: false,
  });
  const form = useQuery({
    queryKey: ['templates', name, 'run-form'],
    queryFn: () => api.getRunForm(name),
    refetchOnWindowFocus: false,
    refetchOnMount: 'always',
    enabled: !resourceDenied,
  });
  const stockCandidate =
    intent.kind === 'run' &&
    props.context?.kind !== 'resource' &&
    (!props.context || props.context.kind === 'person') &&
    (name === 'access-revoke' || name === 'access-remove-observed' || name === 'access-adopt');
  const catalog = useQuery({
    queryKey: ['templates', { published_only: true }],
    queryFn: () => api.listTemplates({ published_only: true }),
    enabled: stockCandidate,
  });
  const unavailable = contextUnavailable(props.context, can('people.read'), person);
  if (resourceDenied)
    return (
      <Dialog open onOpenChange={onOpenChange}>
        <DialogContent>
          <LaunchHeading name={name} intent={intent} />
          <NoPermission permission={can('runs.start') ? 'sources.manage' : 'runs.start'} />
        </DialogContent>
      </Dialog>
    );
  if (
    form.data &&
    form.isFetchedAfterMount &&
    props.draft &&
    props.draft.revision !== form.data.revision
  ) {
    return (
      <Dialog open onOpenChange={onOpenChange}>
        <DialogContent>
          <LaunchHeading name={name} intent={intent} />
          <p role="alert">
            Опубликована новая версия формы. Черновик относится к прежней версии и не будет
            отправлен.
          </p>
          <Button
            type="button"
            className="h-auto min-h-9 whitespace-normal py-2"
            onClick={props.onClearDraft}
          >
            Сбросить черновик и загрузить новую версию
          </Button>
          <Button
            type="button"
            variant="outline"
            onClick={() => {
              onOpenChange(false);
            }}
          >
            {t('close')}
          </Button>
        </DialogContent>
      </Dialog>
    );
  }
  if (
    form.data &&
    form.isFetchedAfterMount &&
    !unavailable &&
    personContextResolved(props.context, person)
  ) {
    if (stockCandidate && catalog.isPending) {
      return (
        <Dialog open onOpenChange={onOpenChange}>
          <DialogContent>
            <LaunchHeading name={name} intent={intent} />
            <SkeletonRows rows={2} />
          </DialogContent>
        </Dialog>
      );
    }
    const stockSchema =
      name === 'access-adopt'
        ? adoptTemplate.launch_form.schema
        : name === 'access-revoke'
          ? revokeTemplate.launch_form.schema
          : removeObservedTemplate.launch_form.schema;
    const stock =
      stockCandidate &&
      catalog.data?.some(
        (item) =>
          item.name === name &&
          item.is_system &&
          item.published &&
          item.revision === form.data.revision,
      ) &&
      sameSchema(form.data.schema, stockSchema);
    if (stock && name !== 'access-adopt') {
      return (
        <ProcessRevokeDialog
          key={JSON.stringify([name, contextIdentity(props.context)])}
          personId={personId}
          personLabel={props.context?.kind === 'person' ? props.context.label : undefined}
          onBack={props.onBack}
          onOpenChange={onOpenChange}
        />
      );
    }
    return (
      <ReadyLaunchDialog
        key={JSON.stringify([name, form.data.revision, contextIdentity(props.context)])}
        {...props}
        form={form.data}
        adoption={Boolean(stock && name === 'access-adopt')}
      />
    );
  }
  const personPending = Boolean(personId) && !person.data;
  return (
    <Dialog open onOpenChange={onOpenChange}>
      <DialogContent>
        <LaunchHeading name={name} intent={intent} />
        <LaunchLoadPlaceholder
          contextUnavailable={unavailable}
          personPending={personPending}
          error={form.error}
          onRetry={form.refetch}
        />
        <Button
          type="button"
          variant="outline"
          onClick={() => {
            onOpenChange(false);
          }}
        >
          {t('close')}
        </Button>
      </DialogContent>
    </Dialog>
  );
}

function sameSchema(left: unknown, right: unknown): boolean {
  if (Array.isArray(left) && Array.isArray(right))
    return (
      left.length === right.length && left.every((value, index) => sameSchema(value, right[index]))
    );
  if (
    left &&
    right &&
    typeof left === 'object' &&
    typeof right === 'object' &&
    !Array.isArray(left) &&
    !Array.isArray(right)
  ) {
    const a = left as Record<string, unknown>;
    const b = right as Record<string, unknown>;
    const keys = Object.keys(a);
    return (
      keys.length === Object.keys(b).length &&
      keys.every((key) => Object.hasOwn(b, key) && sameSchema(a[key], b[key]))
    );
  }
  return left === right;
}

function contextIdentity(context?: LaunchContext): unknown {
  if (!context) return null;
  return context.kind === 'resource'
    ? [
        context.kind,
        context.ref.source_id,
        context.ref.resource_type,
        context.ref.external_id,
        context.observation_id,
      ]
    : [context.kind, context.id];
}

/** Keep only non-secret answers locally; each opening reads the published schema. */
export function ProcessLaunchDialog({
  open,
  ...props
}: Readonly<LaunchDialogProps & { open: boolean }>) {
  const [drafts, setDrafts] = useState<Record<string, LaunchDraft>>({});
  const identity = JSON.stringify([props.name, props.intent.kind, contextIdentity(props.context)]);
  const onClearDraft = () => {
    setDrafts((previous) => {
      return Object.fromEntries(Object.entries(previous).filter(([key]) => key !== identity));
    });
  };
  return open ? (
    <LoadLaunchDialog
      {...props}
      draft={drafts[identity]}
      onDraft={(draft) => {
        setDrafts((previous) => ({ ...previous, [identity]: draft }));
      }}
      onClearDraft={onClearDraft}
    />
  ) : null;
}
