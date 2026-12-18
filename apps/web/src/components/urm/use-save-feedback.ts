import { useLayoutEffect, useRef, useState } from 'react';
import { useMutation, useQueryClient, type QueryClient } from '@tanstack/react-query';
import { toast } from 'sonner';
import { ApiError, ApiValidationError } from '@/api/http';
import { useLanguage, type Language } from '@/i18n/context';
import { translate, type MessageKey } from '@/i18n/messages';

type Operation = 'createRole' | 'updateRole' | 'createSource' | 'updateSource';
type Target = 'name' | 'permissions' | 'kind' | 'config' | 'form';
type Failure = { target: Target; message: MessageKey; path?: string[] };

function general(message: MessageKey): Failure {
  return { target: 'form', message };
}

// Only use the status and recognized locations. Never render response text or paths.
function failureFor(operation: Operation, error: unknown): Failure {
  if (!(error instanceof ApiError)) return general('settingsSaveUnconfirmed');
  const role = operation === 'createRole' || operation === 'updateRole';
  const create = operation === 'createRole' || operation === 'createSource';
  switch (error.status) {
    case 401:
      return general('settingsSaveSignIn');
    case 403:
      return general('settingsSaveDenied');
    case 409:
      if (create)
        return { target: 'name', message: role ? 'settingsRoleExists' : 'sourceNameConflict' };
      return role
        ? { target: 'permissions', message: 'settingsRoleLockout' }
        : general('settingsSaveConflict');
    case 400:
    case 422: {
      if (error instanceof ApiValidationError) {
        for (const { path } of error.violations) {
          if (create && path === '/name')
            return { target: 'name', message: 'settingsNameRejected' };
          if (role && (path === '/permissions' || path.startsWith('/permissions/')))
            return {
              target: 'permissions',
              message: create ? 'settingsRoleCreateFailed' : 'settingsRoleUpdateFailed',
            };
          if (!role && path === '/kind') return { target: 'kind', message: 'sourceKindRejected' };
          if (!role && path.startsWith('/config/')) {
            return {
              target: 'config',
              message: 'sourceParameterRejected',
              path: path
                .slice(8)
                .split('/')
                .map((part) => part.replaceAll('~1', '/').replaceAll('~0', '~')),
            };
          }
        }
      }
      if (!role) return general('sourceSaveFailed');
      return general(create ? 'settingsRoleCreateFailed' : 'settingsRoleUpdateFailed');
    }
    default:
      return general(error.status >= 500 ? 'settingsSaveUnavailable' : 'settingsSaveUnconfirmed');
  }
}

export function valueAtPath(value: unknown, path: readonly string[]): unknown {
  for (const key of path) {
    if (!value || typeof value !== 'object' || !Object.hasOwn(value, key)) return undefined;
    value = (value as Record<string, unknown>)[key];
  }
  return value;
}

type Submission<Draft> = { input: Draft };

interface SaveState<Draft> {
  draft: Draft | null;
  pending: Submission<Draft> | null;
  attempt: number;
  failure: Failure | null;
}

export interface SaveStore<Draft> {
  read: (client: QueryClient, key: string) => SaveState<Draft> | undefined;
  subscribe: (
    client: QueryClient,
    key: string,
    listener: (state: SaveState<Draft> | null) => void,
  ) => () => void;
  publish: (client: QueryClient, key: string, state: SaveState<Draft> | null) => boolean;
  discard: (client: QueryClient, key: string) => void;
}

// A store belongs to one editor type. Dismissal retains edits and validation state.
export function createSaveStore<Draft>(): SaveStore<Draft> {
  type State = SaveState<Draft>;
  type Listener = (state: State | null) => void;
  const clients = new WeakMap<QueryClient, Map<string, State>>();
  const listeners = new WeakMap<QueryClient, Map<string, Set<Listener>>>();

  return {
    read(client: QueryClient, key: string) {
      return clients.get(client)?.get(key);
    },
    subscribe(client: QueryClient, key: string, listener: Listener) {
      const subscriptions = listeners.get(client) ?? new Map<string, Set<Listener>>();
      listeners.set(client, subscriptions);
      const group = subscriptions.get(key) ?? new Set<Listener>();
      subscriptions.set(key, group);
      group.add(listener);
      return () => {
        group.delete(listener);
        if (!group.size) subscriptions.delete(key);
      };
    },
    publish(client: QueryClient, key: string, state: State | null) {
      const records = clients.get(client) ?? new Map<string, State>();
      clients.set(client, records);
      if (state) records.set(key, state);
      else records.delete(key);
      const group = listeners.get(client)?.get(key);
      group?.forEach((listener) => {
        listener(state);
      });
      return Boolean(group?.size);
    },
    discard(client: QueryClient, key: string) {
      const records = clients.get(client);
      if (!records?.get(key)?.pending) records?.delete(key);
    },
  };
}

// Keep the short notification separate from the actionable inline description.
function notifyFailure(failure: Failure, language: Language) {
  switch (failure.message) {
    case 'settingsRoleExists':
      toast.error(translate('settingsRoleExistsToast', language));
      break;
    case 'sourceNameConflict':
      toast.error(translate('sourceNameConflictToast', language));
      break;
    case 'settingsRoleLockout':
      toast.error(translate('settingsRoleLockoutToast', language));
      break;
    default:
      break;
  }
}

function focusError(region: HTMLElement) {
  const invalid = region.querySelector<HTMLElement>('[aria-invalid="true"]');
  invalid?.focus();
  if (invalid && invalid === document.activeElement) return true;
  const message = region.querySelector<HTMLElement>('[data-save-error]');
  message?.focus();
  return Boolean(message && message === document.activeElement);
}

export function useSaveFeedback<Draft>(
  store: SaveStore<Draft>,
  {
    operation,
    editorKey,
    request,
    onSaved,
    onClose,
    waitingForFields = false,
  }: {
    operation: Operation;
    editorKey: string;
    request: (draft: NoInfer<Draft>) => Promise<unknown>;
    onSaved: () => void;
    onClose: () => void;
    waitingForFields?: boolean;
  },
) {
  const client = useQueryClient();
  const { language } = useLanguage();
  const region = useRef<HTMLDivElement>(null);
  const focused = useRef(0);
  const opened = useRef(false);
  const edited = useRef(false);
  function markEdited() {
    edited.current = true;
  }
  const [state, setState] = useState<SaveState<Draft>>(
    () =>
      store.read(client, editorKey) ?? { draft: null, pending: null, attempt: 0, failure: null },
  );
  const { pending, attempt, failure } = state;
  const busy = pending !== null;

  // A completion can close only the editor currently observing this record.
  useLayoutEffect(() => {
    return store.subscribe(client, editorKey, (next) => {
      if (next) setState(next);
      else onClose();
    });
  }, [client, editorKey, onClose, store]);

  // Mutation-level callbacks still run when the submitting observer has unmounted.
  const save = useMutation({
    retry: false,
    networkMode: 'always',
    mutationFn: ({ input }: Submission<Draft>) => request(input),
    onSuccess: (_, submission) => {
      if (store.read(client, editorKey)?.pending !== submission) return;
      store.publish(client, editorKey, null);
      onSaved();
    },
    onError: (error: unknown, submission) => {
      const current = store.read(client, editorKey);
      if (current?.pending !== submission) return;
      const rejected = failureFor(operation, error);
      const visible = store.publish(client, editorKey, {
        draft: current.draft,
        pending: null,
        failure: rejected,
        attempt: current.attempt + 1,
      });
      if (!visible) return;
      if (
        (operation === 'createSource' || operation === 'updateSource') &&
        rejected.message === 'settingsSaveUnavailable'
      ) {
        toast.error(translate('sourceSaveFailed', language));
      } else {
        notifyFailure(rejected, language);
      }
    },
  });

  const waiting = waitingForFields && (failure?.target === 'config' || (!failure && attempt > 0));
  useLayoutEffect(() => {
    if (!opened.current || busy || waiting || focused.current === attempt || !region.current)
      return;
    if (focusError(region.current)) focused.current = attempt;
  }, [attempt, busy, waiting]);

  return {
    draft: state.draft,
    busy,
    attempt,
    failure,
    region,
    markEdited,
    onOpenAutoFocus(event: Event) {
      // Let DialogContent capture the opener before moving focus into a restored draft.
      opened.current = true;
      if (busy) {
        event.preventDefault();
        if (event.target instanceof HTMLElement) event.target.focus();
      } else if (attempt && !waiting && region.current && focusError(region.current)) {
        focused.current = attempt;
        event.preventDefault();
      }
    },
    submit(draft: Draft) {
      if (busy || store.read(client, editorKey)?.pending) return;
      // The submission identifies this request even if dismissal replaces the draft.
      const submission = { input: draft };
      store.publish(client, editorKey, { ...state, pending: submission, draft });
      save.mutate(submission);
    },
    dismiss(draft: Draft) {
      const current = store.read(client, editorKey);
      // A new draft may have edits but no validation yet. Never revive a removed record.
      const canKeepDraft = current
        ? state.draft !== null && current.draft === state.draft
        : state.draft === null && (edited.current || attempt > 0);
      if (!busy && !current?.pending && canKeepDraft) {
        store.publish(client, editorKey, { ...state, draft });
      } else if (
        pending &&
        current?.pending === pending &&
        canKeepDraft &&
        (operation === 'createRole' || operation === 'updateRole')
      ) {
        // Grants can disappear while the role controls are disabled.
        store.publish(client, editorKey, { ...current, draft });
      }
      onClose();
    },
    reset() {
      store.discard(client, editorKey);
      onClose();
    },
    invalid() {
      setState((previous) => ({ ...previous, attempt: previous.attempt + 1 }));
    },
    clear(target: Target) {
      // Both editors clear a field's error on edit, even before the first attempt.
      markEdited();
      setState((previous) =>
        previous.failure?.target === target ? { ...previous, failure: null } : previous,
      );
    },
  };
}
