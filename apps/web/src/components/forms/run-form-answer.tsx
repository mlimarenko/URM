import { useRef, useState } from 'react';
import { useMutation, useQuery, useQueryClient, type UseQueryResult } from '@tanstack/react-query';
import { api, ApiError, type RunFormWait, type RunFormSubmission } from '@/api';
import { Button } from '@/components/ui/button';
import { Panel, PanelHeader } from '@/components/urm/primitives';
import { SkeletonRows } from '@/components/urm/states';
import { useText, type MessageKey } from '@/i18n/messages';
import { SchemaForm } from './schema-form';
import {
  formState,
  initialFormValues,
  requiredFieldsPresent,
  supportsSchema,
  schemaObject,
  safeFormLiteral,
  normalizedSchema,
} from './schema-model';

function failureMessage(error: unknown): MessageKey {
  if (error instanceof ApiError) {
    if (error.status === 401) return 'apiSignInRequired';
    if (error.status === 403) return 'runFormForbidden';
    if (error.status === 409) return 'runFormConflict';
    if (error.status === 410) return 'runFormGone';
    if (error.status === 404) return 'apiObjectMissing';
    if (error.status === 400) return 'runFormInvalid';
  }
  return 'runFormRetry';
}

function diagnosticMessage(reason: string): MessageKey {
  if (reason === 'occupied') return 'runFormOccupied';
  if (reason === 'invalid') return 'runFormInvalid';
  return 'runFormUnavailable';
}

function stopsPolling(error: unknown): boolean {
  return error instanceof ApiError && [403, 404, 410].includes(error.status);
}

function pollInterval(active: boolean, error: unknown, data: RunFormWait | undefined) {
  if (!active || stopsPolling(error) || data?.status === 'cleared') return false;
  return 2500;
}

function answerOutcome(wait: RunFormWait): MessageKey {
  if (wait.status === 'submitted' || wait.outcome === 'completed') return 'runFormSubmitted';
  return 'runFormTerminal';
}

function AnswerQueryState({
  form,
  active,
  accepted,
  answerKey,
  onAccepted,
}: Readonly<{
  form: UseQueryResult<RunFormWait>;
  active: boolean;
  accepted: boolean;
  answerKey: string;
  onAccepted: (wait: RunFormWait) => void;
}>) {
  const t = useText();
  if (!active)
    return (
      <output className="text-sm">{t(accepted ? 'runFormSubmitted' : 'runFormTerminal')}</output>
    );
  if (form.isPending) return <SkeletonRows rows={3} />;
  if (form.error && (!form.data || stopsPolling(form.error)))
    return (
      <>
        <p role="alert" className="text-sm">
          {t(failureMessage(form.error))}
        </p>
        <Button
          variant="outline"
          onClick={() => {
            void form.refetch();
          }}
        >
          {t('retry')}
        </Button>
      </>
    );
  if (form.data.status === 'waiting')
    return (
      <AnswerFields
        key={`${answerKey}/${String(form.data.revision)}`}
        wait={form.data}
        active={active}
        onAccepted={onAccepted}
      />
    );
  return <output className="text-sm">{t(answerOutcome(form.data))}</output>;
}

function submissionId(): string {
  // getRandomValues is available on isolated HTTP stands too; randomUUID is
  // restricted to secure contexts. Keep one CSPRNG-backed UUIDv4 path.
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  const bits = new DataView(bytes.buffer);
  bits.setUint8(6, (bits.getUint8(6) & 0x0f) | 0x40);
  bits.setUint8(8, (bits.getUint8(8) & 0x3f) | 0x80);
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

function AnswerFields({
  wait,
  active,
  onAccepted,
}: Readonly<{
  wait: RunFormWait;
  active: boolean;
  onAccepted: (wait: RunFormWait) => void;
}>) {
  const t = useText();
  const [values, setValues] = useState(() => {
    const defaults = initialFormValues(wait.schema);
    const properties = schemaObject(schemaObject(wait.schema)?.properties) ?? {};
    const proposal = Object.fromEntries(
      Object.entries(wait.initial_values ?? {}).filter(([name, value]) => {
        if (!Object.hasOwn(properties, name)) return false;
        const field = normalizedSchema(
          schemaObject(properties[name]) ?? {},
          schemaObject(wait.schema) ?? {},
        );
        return (
          field !== null &&
          field.writeOnly !== true &&
          field.format !== 'password' &&
          field.format !== 'urm-secret-ref' &&
          safeFormLiteral(value)
        );
      }),
    );
    return formState(wait.schema, { ...defaults, ...proposal }).values;
  });
  const [attempted, setAttempted] = useState(false);
  // Memory only: a lost response can be retried with exactly the same request.
  // An edited payload gets a new identity, never silently replaces an answer.
  const submission = useRef<{ fingerprint: string; body: RunFormSubmission } | null>(null);
  const submit = useMutation({
    gcTime: 0,
    mutationFn: (body: RunFormSubmission) => api.submitRunForm(wait.run_id, wait.wait_id, body),
    onSuccess: onAccepted,
  });
  const supported = supportsSchema(wait.schema);
  const fenced = submit.error instanceof ApiError && [403, 409, 410].includes(submit.error.status);
  const diagnostics = Array.isArray(wait.diagnostics)
    ? wait.diagnostics.slice(0, 32).flatMap((value: unknown) => {
        const issue = schemaObject(value);
        const properties = schemaObject(schemaObject(wait.schema)?.properties) ?? {};
        if (!issue || typeof issue.field !== 'string' || !Object.hasOwn(properties, issue.field))
          return [];
        const field = normalizedSchema(
          schemaObject(properties[issue.field]) ?? {},
          schemaObject(wait.schema) ?? {},
        );
        if (!field || field.writeOnly === true || field.format === 'password') return [];
        const reason = issue.reason_code;
        if (reason !== 'occupied' && reason !== 'invalid' && reason !== 'unavailable') return [];
        return [
          {
            field: issue.field,
            title: typeof field.title === 'string' ? field.title : issue.field,
            reason,
          },
        ];
      })
    : [];
  return (
    <form
      className="flex min-w-0 flex-col gap-4"
      onSubmit={(event) => {
        event.preventDefault();
        setAttempted(true);
        if (
          !active ||
          fenced ||
          submit.isPending ||
          !supported ||
          !requiredFieldsPresent(wait.schema, values)
        )
          return;
        const answers = formState(wait.schema, values).values;
        const fingerprint = JSON.stringify(answers);
        if (submission.current?.fingerprint !== fingerprint) {
          submission.current = {
            fingerprint,
            body: {
              revision: wait.revision,
              submission_id: submissionId(),
              values: answers as RunFormSubmission['values'],
            },
          };
        }
        submit.mutate(submission.current.body);
      }}
    >
      <fieldset disabled={!active || fenced || submit.isPending} className="min-w-0">
        {diagnostics.map((issue, index) => (
          <p
            key={`${issue.field}/${String(index)}`}
            id={`form-issue-${wait.wait_id}-${issue.field}-${String(index)}`}
            role="alert"
            className="text-sm text-danger"
          >
            {issue.title}: {t(diagnosticMessage(issue.reason))}
          </p>
        ))}
        <SchemaForm
          schema={wait.schema}
          value={values}
          onChange={setValues}
          secretMode="value"
          secretNames={[]}
          attempted={attempted}
          fieldAttributes={(path) => {
            const linked = diagnostics.flatMap((issue, index) =>
              path.length === 1 && path[0] === issue.field
                ? [`form-issue-${wait.wait_id}-${issue.field}-${String(index)}`]
                : [],
            );
            return linked.length
              ? { 'aria-describedby': linked.join(' '), 'aria-invalid': true }
              : {};
          }}
        />
      </fieldset>
      {submit.error ? (
        <p role="alert" className="text-sm text-danger">
          {t(failureMessage(submit.error))}
        </p>
      ) : null}
      {!active ? <output className="text-sm">{t('runFormTerminal')}</output> : null}
      <Button
        type="submit"
        disabled={!active || fenced || submit.isPending || !supported}
        className="self-start"
      >
        {t(submit.isPending ? 'runFormSending' : 'runFormSubmit')}
      </Button>
    </form>
  );
}

export function RunFormAnswer({
  runId,
  waitId,
  name,
  active,
  accepted = false,
}: Readonly<{
  runId: string;
  waitId: string;
  name: string;
  active: boolean;
  accepted?: boolean;
}>) {
  const t = useText();
  const queryClient = useQueryClient();
  const queryKey = ['run-form', runId, waitId];
  const form = useQuery({
    queryKey,
    queryFn: () => api.getRunFormWait(runId, waitId),
    enabled: active,
    retry: false,
    // Protected answers, especially secrets, must not outlive this mounted panel.
    gcTime: 0,
    refetchInterval: (query) => pollInterval(active, query.state.error, query.state.data),
  });
  return (
    <Panel className="min-w-0">
      <PanelHeader title={t('runFormTitle', { name })} />
      <div className="flex min-w-0 flex-col gap-4 p-4">
        <AnswerQueryState
          answerKey={`${runId}/${waitId}`}
          form={form}
          active={active}
          accepted={accepted}
          onAccepted={(wait) => {
            queryClient.setQueryData(queryKey, wait);
            void queryClient.invalidateQueries({ queryKey: ['runs', runId] });
          }}
        />
      </div>
    </Panel>
  );
}
