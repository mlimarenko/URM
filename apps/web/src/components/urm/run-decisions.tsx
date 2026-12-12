import { useRef, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  api,
  ApiError,
  type RunDecision,
  type RunDecisionAction,
  type RunDecisionKind,
  type RunDecisionList,
  type RunDecisionStatus,
} from '@/api';
import { Button } from '@/components/ui/button';
import { Mono, Panel, PanelHeader, Pill, type Tone } from '@/components/urm/primitives';
import { ErrorState } from '@/components/urm/states';
import { formatDateTime } from '@/lib/format';
import { useText, type MessageKey } from '@/i18n/messages';

const KIND_LABEL: Record<RunDecisionKind, MessageKey> = {
  approval: 'runDecisionKindApproval',
  pause: 'runDecisionKindPause',
};

const STATUS_LABEL: Record<RunDecisionStatus, MessageKey> = {
  waiting: 'runDecisionStatusWaiting',
  decided: 'runDecisionStatusDecided',
  completed: 'runDecisionStatusCompleted',
  canceled: 'runDecisionStatusCanceled',
  expired: 'runDecisionStatusExpired',
};

const STATUS_TONE: Record<RunDecisionStatus, Tone> = {
  waiting: 'warn',
  decided: 'brand',
  completed: 'ok',
  canceled: 'unknown',
  expired: 'danger',
};

const ACTION_LABEL: Record<RunDecisionAction, MessageKey> = {
  approve: 'runDecisionApprove',
  reject: 'runDecisionReject',
  resume: 'runDecisionResume',
  skip: 'runDecisionSkip',
};

function actionVariant(action: RunDecisionAction): 'destructive' | 'outline' | 'default' {
  if (action === 'reject') return 'destructive';
  if (action === 'skip') return 'outline';
  return 'default';
}

/** Порядок кнопок один для всех ожиданий, даже если сервер прислал другой. */
const ACTION_ORDER: readonly RunDecisionAction[] = ['approve', 'reject', 'resume', 'skip'];

function newDecisionId(): string {
  // `crypto.randomUUID` ограничен secure context, а изолированный HTTP-стенд
  // тоже должен отправлять идемпотентный ключ. Собираем UUIDv4 из CSPRNG:
  // восемь hex-цифр из каждого случайного слова, затем фиксируем версию и вариант.
  const words = crypto.getRandomValues(new Uint32Array(4));
  const digits = Array.from(words, (word) => word.toString(16).padStart(8, '0')).join('');
  const variant = (8 + (Number.parseInt(digits.slice(16, 17), 16) % 4)).toString(16);
  const body = `${digits.slice(0, 12)}4${digits.slice(13, 16)}${variant}${digits.slice(17)}`;
  return [
    body.slice(0, 8),
    body.slice(8, 12),
    body.slice(12, 16),
    body.slice(16, 20),
    body.slice(20),
  ].join('-');
}

function attemptKey(waitId: string, action: RunDecisionAction, revision: number): string {
  return `${waitId}/${action}/${String(revision)}`;
}

function stopsPolling(error: unknown): boolean {
  return error instanceof ApiError && [401, 403, 404, 410].includes(error.status);
}

function failureMessage(error: unknown): MessageKey {
  if (error instanceof ApiError) {
    if (error.status === 401) return 'apiSignInRequired';
    if (error.status === 403) return 'runDecisionForbidden';
    if (error.status === 404 || error.status === 410) return 'runDecisionMissing';
    if (error.status === 409) return 'runDecisionConflict';
  }
  return 'runDecisionRetry';
}

function WaitControls({
  wait,
  canDecide,
  active,
  pendingAction,
  failure,
  onDecide,
}: Readonly<{
  wait: RunDecision;
  canDecide: boolean;
  active: boolean;
  pendingAction: RunDecisionAction | null;
  failure: MessageKey | null;
  onDecide: (action: RunDecisionAction) => void;
}>) {
  const t = useText();
  const permitted = ACTION_ORDER.filter((action) => wait.allowed_actions.includes(action));
  const control = (() => {
    if (!active) return <p className="text-sm text-muted-foreground">{t('runDecisionFenced')}</p>;
    if (!canDecide)
      return <p className="text-sm text-muted-foreground">{t('runDecisionNoPermission')}</p>;
    if (permitted.length === 0)
      return <p className="text-sm text-muted-foreground">{t('runDecisionNoActions')}</p>;
    return (
      <div className="flex flex-wrap items-center gap-2">
        {permitted.map((action) => (
          <Button
            key={action}
            type="button"
            size="sm"
            variant={actionVariant(action)}
            disabled={pendingAction !== null}
            onClick={() => {
              onDecide(action);
            }}
          >
            {pendingAction === action ? t('runDecisionSending') : t(ACTION_LABEL[action])}
          </Button>
        ))}
      </div>
    );
  })();
  return (
    <div className="flex flex-col gap-2">
      {wait.status === 'waiting' ? (
        control
      ) : (
        <p className="text-sm text-muted-foreground">
          {t(STATUS_LABEL[wait.status])}
          {wait.action
            ? ` · ${t('runDecisionTaken', { action: t(ACTION_LABEL[wait.action]) })}`
            : ''}
        </p>
      )}
      {wait.status === 'decided' ? (
        <p className="text-xs text-muted-foreground">{t('runDecisionRecorded')}</p>
      ) : null}
      {failure ? (
        <p role="alert" className="text-sm text-danger">
          {t(failure)}
        </p>
      ) : null}
    </div>
  );
}

/**
 * Общий блок ожиданий approval/pause в карточке запуска. Право решать приходит
 * с сервера (`allowed_actions`), поэтому неподтверждённое право не рисует
 * действие, а ожидание остаётся видимым. Состояние шагов и графа здесь не
 * меняется: принятое решение лишь запускает обработку у воркера.
 */
export function RunDecisions({
  runId,
  canDecide,
  active,
}: Readonly<{
  runId: string;
  /** `runs.decide` у текущей сессии; отдельно от назначения на ожидание. */
  canDecide: boolean;
  /** Запуск ещё идёт и не отменяется — иначе действия закрыты, а ожидание видно. */
  active: boolean;
}>) {
  const t = useText();
  const queryClient = useQueryClient();
  const queryKey = ['run-decisions', runId];
  const [failure, setFailure] = useState<{ waitId: string; message: MessageKey } | null>(null);
  const [pendingAction, setPendingAction] = useState<RunDecisionAction | null>(null);
  // Живой опрос нужен, пока запуск идёт: новое ожидание появляется без правки шагов.
  const decisions = useQuery({
    queryKey,
    queryFn: () => api.getRunDecisions(runId),
    retry: false,
    refetchInterval: (query) => (active && !stopsPolling(query.state.error) ? 2500 : false),
  });
  const inFlight = useRef(false);
  // Одна попытка действия — один ключ идемпотентности: повтор после обрыва сети
  // отправляет ровно то же тело, а новая revision получает новый ключ.
  const identities = useRef(new Map<string, string>());
  const submit = useMutation({
    gcTime: 0,
    mutationFn: ({
      wait,
      action,
      decisionId,
    }: {
      wait: RunDecision;
      action: RunDecisionAction;
      decisionId: string;
    }) =>
      api.submitRunDecision(runId, wait.wait_id, {
        decision_id: decisionId,
        expected_revision: wait.revision,
        action,
      }),
    onSuccess: (updated) => {
      queryClient.setQueryData<RunDecisionList>(queryKey, (current) =>
        current
          ? {
              items: current.items.map((item) =>
                item.wait_id === updated.wait_id ? updated : item,
              ),
            }
          : current,
      );
      setFailure(null);
      void queryClient.invalidateQueries({ queryKey: ['runs', runId] });
    },
    onError: (error, { wait, action }) => {
      setFailure({ waitId: wait.wait_id, message: failureMessage(error) });
      if (error instanceof ApiError && [404, 409, 410].includes(error.status)) {
        identities.current.delete(attemptKey(wait.wait_id, action, wait.revision));
        void decisions.refetch();
      }
    },
    onSettled: () => {
      inFlight.current = false;
      setPendingAction(null);
    },
  });
  const decide = (wait: RunDecision, action: RunDecisionAction) => {
    if (inFlight.current || submit.isPending) return;
    const key = attemptKey(wait.wait_id, action, wait.revision);
    const decisionId = identities.current.get(key) ?? newDecisionId();
    identities.current.set(key, decisionId);
    inFlight.current = true;
    setPendingAction(action);
    setFailure(null);
    submit.mutate({ wait, action, decisionId });
  };

  if (decisions.isPending) return null;
  if (decisions.error)
    return (
      <Panel>
        <PanelHeader title={t('runDecisionsTitle')} />
        <ErrorState error={decisions.error} onRetry={decisions.refetch} compact />
      </Panel>
    );
  const items = decisions.data.items;
  if (items.length === 0) return null;
  return (
    <Panel>
      <PanelHeader title={t('runDecisionsTitle')} />
      <ul className="flex flex-col divide-y divide-border">
        {items.map((wait) => (
          <li key={wait.wait_id} className="flex flex-col gap-3 py-3 first:pt-0 last:pb-0">
            <div className="flex flex-wrap items-start justify-between gap-2">
              <div className="min-w-0">
                <p className="text-sm font-medium [overflow-wrap:anywhere]">
                  {t(KIND_LABEL[wait.kind])} · <Mono>{wait.node_id}</Mono>
                  {wait.occurrence > 1 ? (
                    <span className="text-muted-foreground">
                      {' · '}
                      {t('runDecisionOccurrence', { count: wait.occurrence })}
                    </span>
                  ) : null}
                </p>
                <p className="mt-1 text-xs text-muted-foreground">
                  {t('runDecisionOpened', { date: formatDateTime(wait.opened_at) })}
                  {' · '}
                  {wait.deadline_at
                    ? t('runDecisionDeadline', { date: formatDateTime(wait.deadline_at) })
                    : t('runDecisionNoDeadline')}
                </p>
              </div>
              <Pill tone={STATUS_TONE[wait.status]}>{t(STATUS_LABEL[wait.status])}</Pill>
            </div>
            <WaitControls
              wait={wait}
              canDecide={canDecide}
              active={active}
              pendingAction={pendingAction}
              failure={failure?.waitId === wait.wait_id ? failure.message : null}
              onDecide={(action) => {
                decide(wait, action);
              }}
            />
          </li>
        ))}
      </ul>
    </Panel>
  );
}
