import {
  useCallback,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
  type Dispatch,
  type ReactNode,
  type RefObject,
} from 'react';
import { useQuery } from '@tanstack/react-query';
import { useBlocker } from '@tanstack/react-router';
import { AlertTriangle, ChevronRight, Plus, Save, X } from 'lucide-react';
import { toast } from 'sonner';
import {
  api,
  type ActionDefinition,
  type ProcessBody,
  type ProcessNode,
  type Violation,
} from '@/api';
import { Button } from '@/components/ui/button';
import { PaneHeader } from '@/components/urm/primitives';
import { ProcessLaunchForm } from '@/components/forms/process-launch-form';
import { ProcessExports } from '@/components/forms/process-exports';
import { ProcessNotifications } from '@/components/notifications/process-notifications';
import { launchFormFields } from '@/components/forms/launch-form-model';
import { normalizedSchema, schemaObject } from '@/components/forms/schema-model';
import { useCatalogFormSchemas } from '@/components/forms/form-query';
import { useSession } from '@/hooks/use-session';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { useText } from '@/i18n/messages';
import { useLanguage } from '@/i18n/context';
import { Canvas } from './canvas';
import { CanvasHistoryControls, CanvasViewModeToggle } from './canvas-toolbar';
import type { RunStepStatus } from './canvas-node';
import { useNarrowLayout } from './hooks/use-narrow-layout';
import { BlockInspector } from './inspector/block-inspector';
import { actionDefaults } from './inspector/action-inputs';
import { buildReferences } from './inspector/references';
import { useChildCatalogData } from './inspector/child-catalog';
import { ChildCatalogProvider } from './inspector/child-catalog-provider';
import type { ActionCatalog } from './inspector/types';
import { RenameNodeContext } from './inspector/save-guard';
import { useNodeRename } from './hooks/use-node-rename';
import {
  SaveGuardContext,
  type RegisterSaveGuard,
  type SaveGuardRegistration,
} from './inspector/save-guard';
import { BlockPalette, type PaletteBlock } from './palette';
import { NodeList } from './node-list';
import { NarrowInspectorSheet } from './narrow-inspector-sheet';
import { ProcessStartGuide } from './start-guide';
import { bodyToDoc, docToBody } from './model/body-layout';
import {
  graphViolationLabel,
  indexViolations,
  parseViolationPath,
  validateGraphBody,
} from './model/diagnostics';
import {
  canRedo,
  canUndo,
  editorReducer,
  initialEditorState,
  isStarterDraft,
  type EditorAction,
  type EditorState,
} from './model/editor-state';
import { nodeDisplayLabel } from './model/node-label';
import { emptySelection } from './model/types';

/**
 * Оболочка конструктора процесса: собирает палитру, холст и инспектор в одну
 * рабочую область и владеет документом (editorReducer). Каталог открывается
 * по запросу, свойства — по выбору блока. Узкий экран показывает список блоков,
 * компактный холст и панели в Dialog/Sheet. Страницы передают тело и способ
 * сохранения; запросы каталога действий и секретов живут здесь.
 */

/** Locale-independent key order: the canonical form must not depend on the host. */
function compareKeys(a: readonly [string, unknown], b: readonly [string, unknown]): number {
  if (a[0] < b[0]) return -1;
  if (a[0] > b[0]) return 1;
  return 0;
}

/** Канонический обход: порядок ключей объекта не влияет на сравнение тела. */
function canonical(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(canonical);
  if (value !== null && typeof value === 'object') {
    const entries = Object.entries(value as Record<string, unknown>).sort(compareKeys);
    return Object.fromEntries(entries.map(([key, nested]) => [key, canonical(nested)]));
  }
  return value;
}

function sameBody(a: ProcessBody, b: ProcessBody): boolean {
  return JSON.stringify(canonical(a)) === JSON.stringify(canonical(b));
}

/** Contextual properties occupy space only after a block or connection is selected. */
function InspectorAside({
  onClose,
  children,
}: Readonly<{ onClose: () => void; children: ReactNode }>) {
  const t = useText();
  return (
    <aside
      aria-label={t('graphNodeParams')}
      className="flex w-80 min-w-0 shrink-0 flex-col border-l border-border bg-card"
    >
      <PaneHeader
        title={t('graphNodeParams')}
        actions={
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label={t('canvasCloseInspector')}
            onClick={onClose}
          >
            <X className="size-4" aria-hidden="true" />
          </Button>
        }
      />
      <div className="min-h-0 min-w-0 flex-1 overflow-y-auto p-3 scrollbar-thin">{children}</div>
    </aside>
  );
}

/** Выезжающая панель инспектора для узкого экрана: закрытие снимает выбор. */
function InspectorSheet({
  open,
  dispatch,
  children,
}: Readonly<{
  open: boolean;
  dispatch: Dispatch<EditorAction>;
  children: ReactNode;
}>) {
  const t = useText();
  return (
    <NarrowInspectorSheet
      open={open}
      onOpenChange={(next) => {
        if (!next) dispatch({ type: 'setSelection', selection: emptySelection() });
      }}
      title={t('graphNodeParams')}
    >
      {children}
    </NarrowInspectorSheet>
  );
}

export interface ProcessWorkspaceProps {
  body: ProcessBody;
  parentPublished?: boolean | undefined;
  executionManifest?: unknown;
  violations?: readonly Violation[] | undefined;
  readOnly?: boolean | undefined;
  statuses?: Readonly<Record<string, RunStepStatus>> | undefined;
  onSelectNode?: ((nodeId: string) => void) | undefined;
  onSave?: ((body: ProcessBody) => void) | undefined;
  saving?: boolean | undefined;
  onDirtyChange?: ((dirty: boolean) => void) | undefined;
  /** First revision of a new process: show the creation guide until configured. */
  newDraft?: boolean | undefined;
}

/** Keep the same canvas and camera when side panels become sheets. */
function GraphWorkspace(
  props: Readonly<{
    narrow: boolean;
    readOnly: boolean;
    viewMode: 'diagram' | 'list';
    onChangeViewMode: (mode: 'diagram' | 'list') => void;
    onValidate: (() => void) | undefined;
    onSelectNode?: ((nodeId: string) => void) | undefined;
    state: EditorState;
    catalog: readonly ActionDefinition[] | undefined;
    dispatch: Dispatch<EditorAction>;
    violations?: readonly Violation[] | undefined;
    statuses?: Readonly<Record<string, RunStepStatus>> | undefined;
    renamePending: boolean;
    hasSelection: boolean;
    inspector: ReactNode;
    onSave?: (() => void) | undefined;
    saveDisabled: boolean;
    palettePane: ReactNode;
    onOpenPalette: () => void;
    onCloseInspector: () => void;
  }>,
) {
  const t = useText();
  const { narrow, readOnly, viewMode } = props;
  const showDesktopList = !narrow && viewMode === 'list';
  return (
    <>
      {narrow && !readOnly ? (
        <div className="flex flex-wrap items-center gap-2">
          <CanvasHistoryControls
            canUndo={canUndo(props.state) && !props.renamePending}
            canRedo={canRedo(props.state) && !props.renamePending}
            onUndo={() => {
              props.dispatch({ type: 'undo' });
            }}
            onRedo={() => {
              props.dispatch({ type: 'redo' });
            }}
          />
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={props.renamePending}
            onClick={props.onOpenPalette}
          >
            <Plus className="size-3.5" aria-hidden="true" />
            {t('canvasOpenPalette')}
          </Button>
          {props.onSave ? (
            <Button type="button" size="sm" disabled={props.saveDisabled} onClick={props.onSave}>
              <Save className="size-3.5" aria-hidden="true" />
              {t('canvasSave')}
            </Button>
          ) : null}
        </div>
      ) : null}
      <div
        className={`flex min-w-0 shrink-0 overflow-hidden rounded-lg border border-border bg-card ${
          narrow ? 'h-[clamp(360px,65dvh,600px)]' : 'h-[max(520px,calc(100dvh-14.5rem))]'
        }`}
      >
        {!readOnly && !narrow && props.palettePane ? (
          <fieldset disabled={props.renamePending} className="m-0 min-h-0 min-w-0 border-0 p-0">
            {props.palettePane}
          </fieldset>
        ) : null}
        {showDesktopList ? (
          <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
            <div className="flex items-center justify-between gap-2 border-b border-border px-3 py-2">
              <CanvasViewModeToggle viewMode={viewMode} onChange={props.onChangeViewMode} />
              {!readOnly && props.onSave ? (
                <Button
                  type="button"
                  size="sm"
                  disabled={props.saveDisabled}
                  onClick={props.onSave}
                >
                  <Save className="size-4" aria-hidden="true" />
                  {t('canvasSave')}
                </Button>
              ) : null}
            </div>
            <div className="min-h-0 flex-1 overflow-y-auto p-3">
              <NodeList
                readOnly={readOnly}
                catalog={props.catalog}
                body={props.state.doc.body}
                selection={props.state.selection}
                dispatch={props.dispatch}
                violations={props.violations}
              />
            </div>
          </div>
        ) : (
          <Canvas
            editingLocked={props.renamePending}
            catalog={props.catalog}
            state={props.state}
            dispatch={props.dispatch}
            violations={props.violations}
            readOnly={readOnly || narrow}
            statuses={props.statuses}
            viewMode={narrow ? undefined : viewMode}
            onToggleViewMode={narrow ? undefined : props.onChangeViewMode}
            onValidate={props.onValidate}
            onSelectNode={props.onSelectNode}
            onSave={props.onSave}
            saveDisabled={props.saveDisabled}
            onOpenPalette={props.onOpenPalette}
          />
        )}
        {!narrow && props.hasSelection ? (
          <InspectorAside onClose={props.onCloseInspector}>{props.inspector}</InspectorAside>
        ) : null}
      </div>
      {narrow ? (
        <>
          <fieldset disabled={props.renamePending} className="m-0 min-w-0 border-0 p-0">
            <NodeList
              readOnly={readOnly}
              catalog={props.catalog}
              body={props.state.doc.body}
              selection={props.state.selection}
              dispatch={props.dispatch}
              violations={props.violations}
            />
          </fieldset>
          <InspectorSheet open={props.hasSelection} dispatch={props.dispatch}>
            {props.inspector}
          </InspectorSheet>
        </>
      ) : null}
    </>
  );
}

/** Block palette as a narrow-screen dialog; only mounted while open or narrow. */
function PaletteDialog(
  props: Readonly<{
    narrow: boolean;
    open: boolean;
    catalog: ActionCatalog;
    selectedId: string | null;
    readOnly: boolean;
    onAdd: (block: PaletteBlock) => void;
    onClose: () => void;
  }>,
) {
  return (
    <Dialog
      open={props.narrow && props.open}
      onOpenChange={(next) => {
        if (!next) props.onClose();
      }}
    >
      <BlockPalette
        variant="dialog"
        catalog={props.catalog}
        selectedId={props.selectedId}
        readOnly={props.readOnly}
        onAdd={(block) => {
          props.onAdd(block);
          props.onClose();
        }}
      />
    </Dialog>
  );
}

/** Block palette pane for the desktop shell. */
function PalettePane(
  props: Readonly<{
    catalog: ActionCatalog;
    selectedId: string | null;
    readOnly: boolean;
    onAdd: (block: PaletteBlock) => void;
    onClose: () => void;
  }>,
) {
  const t = useText();
  return (
    <BlockPalette
      catalog={props.catalog}
      selectedId={props.selectedId}
      readOnly={props.readOnly}
      onAdd={props.onAdd}
      headerAction={
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          aria-label={t('paneCollapse', { title: t('paletteBlocksTitle') })}
          onClick={props.onClose}
        >
          <X className="size-4" aria-hidden="true" />
        </Button>
      }
    />
  );
}

/** Confirmation shown when leaving with unsaved changes. */
function LeaveDialog(
  props: Readonly<{
    open: boolean;
    t: ReturnType<typeof useText>;
    onStay: () => void;
    onLeave: () => void;
  }>,
) {
  return (
    <Dialog
      open={props.open}
      onOpenChange={(next) => {
        if (!next) props.onStay();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{props.t('workspaceLeaveTitle')}</DialogTitle>
          <DialogDescription>{props.t('workspaceLeaveDescription')}</DialogDescription>
        </DialogHeader>
        <div className="flex justify-end gap-2">
          <Button type="button" variant="outline" size="sm" onClick={props.onStay}>
            {props.t('workspaceLeaveStay')}
          </Button>
          <Button type="button" variant="destructive" size="sm" onClick={props.onLeave}>
            {props.t('workspaceLeaveConfirm')}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}

/** A save is offered only when the shell can persist and the editor is writable. */
function saveEnabled(readOnly: boolean, onSave: unknown): boolean {
  return !readOnly && Boolean(onSave);
}

/** Dirty when the editable body differs from the laid-out baseline or a draft is open. */
function workspaceDirty(
  readOnly: boolean,
  current: ProcessBody,
  baseline: ProcessBody,
  hasPendingOrInvalidDraft: boolean,
): boolean {
  return !readOnly && (!sameBody(current, baseline) || hasPendingOrInvalidDraft);
}

/** Snapshot the save relies on, refreshed each render so a submitted body stays current. */
interface SaveEnvironment {
  body: ProcessBody;
  readOnly: boolean;
  onSave?: ((body: ProcessBody) => void) | undefined;
}

function workspaceSelection(selection: EditorState['selection']) {
  return {
    selectedId: selection.nodeIds.length === 1 ? (selection.nodeIds[0] ?? null) : null,
    hasSelection: selection.nodeIds.length > 0 || selection.edgeIndexes.length > 0,
  };
}

function workspaceFormFields(schema: unknown) {
  const root = schemaObject(schema);
  const properties = schemaObject(root?.properties);
  const required = Array.isArray(root?.required) ? root.required : [];
  return launchFormFields(root).map((field) => {
    const child = schemaObject(properties?.[field.name]);
    return {
      ...field,
      schema: root && child ? (normalizedSchema(child, root) ?? undefined) : undefined,
      bindingSchema: child ?? undefined,
      schemaRoot: root ?? undefined,
      present: required.includes(field.name) || (child !== null && Object.hasOwn(child, 'default')),
    };
  });
}

/** Reset the editor only when the persisted body actually changed (e.g. undo, reload). */
function syncEditorBody(
  sourceBody: ProcessBody,
  body: ProcessBody,
  setSourceBody: (next: ProcessBody) => void,
  dispatch: Dispatch<EditorAction>,
): void {
  if (sourceBody === body) return;
  setSourceBody(body);
  if (!sameBody(sourceBody, body)) dispatch({ type: 'reset', body });
}

/** Ctrl/Cmd+S runs the same serialized save the toolbar uses. */
function useSaveShortcut(enabled: boolean, performSave: () => Promise<void>): void {
  useEffect(() => {
    if (!enabled) return;
    const onKeyDown = (event: KeyboardEvent): void => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') {
        event.preventDefault();
        void performSave();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [enabled, performSave]);
}

/** Commit field drafts before a save; a veto keeps the visible field honest. */
async function awaitSaveGuards(
  guards: readonly SaveGuardRegistration[],
  environment: RefObject<SaveEnvironment>,
  submitted: ProcessBody,
  getBody: () => ProcessBody,
): Promise<void> {
  for (const registration of guards) {
    if (!(await registration.guard())) return;
  }
  // Read the environment *after* awaiting: props may have changed while a guard
  // ran, and a save may not fire a callback the current render replaced.
  const current = environment.current;
  if (current.readOnly || current.body !== submitted) return;
  current.onSave?.(getBody());
}

/** Native validity and field drafts gate a rename before the server sees it. */
async function requestRenameWithGuards(
  inspector: HTMLFieldSetElement | null,
  guards: ReadonlySet<SaveGuardRegistration>,
  rename: (id: string, nextId: string, name: string) => Promise<boolean>,
  id: string,
  nextId: string,
  name: string,
): Promise<boolean> {
  // Native scalar controls already own customValidity; do not remount away a bad draft.
  const invalidControl = inspector?.querySelector<HTMLElement>(':invalid');
  if (invalidControl) {
    invalidControl.focus();
    return false;
  }
  for (const registration of guards) {
    if (registration.phase !== 'identity' && !(await registration.guard())) return false;
  }
  return rename(id, nextId, name);
}

/** Catalog form schemas keyed by node id; inline forms carry their own schema. */
function buildLateFormSchemas(
  nodes: readonly ProcessNode[],
  schemaFor: (form: NonNullable<ProcessNode['form']>) => unknown,
): Map<string, unknown> {
  const schemas = new Map<string, unknown>();
  for (const node of nodes) {
    if (node.type !== 'form' || node.form?.kind !== 'catalog') continue;
    const schema = schemaFor(node.form);
    if (schema) schemas.set(node.id, schema);
  }
  return schemas;
}

/** Pinned-schema loading/error notices for the inspector fieldset. */
function renderSchemaNotices(props: {
  pending: boolean;
  unavailable: boolean;
  loadingText: string;
  unavailableText: string;
}): ReactNode {
  return (
    <>
      {props.pending ? (
        <output className="block text-xs text-muted-foreground">{props.loadingText}</output>
      ) : null}
      {props.unavailable ? (
        <p role="alert" className="text-xs text-danger">
          {props.unavailableText}
        </p>
      ) : null}
    </>
  );
}

/** Read-only and unsaved hints share the workspace status line above the canvas. */
function WorkspaceStatus({
  readOnly,
  dirty,
  saving,
}: Readonly<{ readOnly: boolean; dirty: boolean; saving: boolean }>): ReactNode {
  const t = useText();
  if (readOnly) {
    return (
      <output className="text-xs text-muted-foreground">
        {t(saving ? 'saving' : 'workspacePublishedHint')}
      </output>
    );
  }
  if (!dirty) return null;
  return <output className="text-xs font-medium text-warn">{t('workspaceUnsaved')}</output>;
}

export function ProcessWorkspace({
  body,
  parentPublished = false,
  executionManifest,
  violations,
  readOnly: viewOnly = false,
  statuses,
  onSelectNode,
  onSave,
  saving = false,
  onDirtyChange,
  newDraft = false,
}: Readonly<ProcessWorkspaceProps>) {
  const t = useText();
  const { language } = useLanguage();
  // The save response can replace the document. Fence every write through the
  // existing read-only owner until it settles, retaining dirty/navigation state.
  const readOnly = viewOnly || saving;
  const { can } = useSession();
  const workspace = useRef<HTMLDivElement>(null);
  const { narrow: measuredNarrow, paletteDialog } = useNarrowLayout(workspace);
  const [state, dispatch] = useReducer(editorReducer, body, initialEditorState);
  // The rename owner tracks writes synchronously, so awaited save guards
  // serialize the committed response rather than the previous React render.
  const [sourceBody, setSourceBody] = useState(body);
  syncEditorBody(sourceBody, body, setSourceBody, dispatch);
  const renameState = useNodeRename(body, readOnly, state, dispatch);
  const renameDispatch = renameState.dispatch;
  const getBody = renameState.getBody;
  const rename = renameState.rename;

  const saveGuards = useRef(new Set<SaveGuardRegistration>());
  const inspectorElement = useRef<HTMLFieldSetElement | null>(null);
  const requestRename = useCallback(
    (id: string, nextId: string, name: string) =>
      requestRenameWithGuards(
        inspectorElement.current,
        saveGuards.current,
        rename,
        id,
        nextId,
        name,
      ),
    [rename],
  );
  const [hasPendingOrInvalidDraft, setHasPendingOrInvalidDraft] = useState(false);
  const [hasInvalidNumericDraft, setHasInvalidNumericDraft] = useState(false);
  const registerSaveGuard = useCallback<RegisterSaveGuard>((registration) => {
    saveGuards.current.add(registration);
    setHasPendingOrInvalidDraft([...saveGuards.current].some((entry) => entry.hasDraft));
    setHasInvalidNumericDraft([...saveGuards.current].some((entry) => entry.phase === 'numeric'));
    return () => {
      saveGuards.current.delete(registration);
      setHasPendingOrInvalidDraft([...saveGuards.current].some((entry) => entry.hasDraft));
      setHasInvalidNumericDraft([...saveGuards.current].some((entry) => entry.phase === 'numeric'));
    };
  }, []);
  // Moving the inspector between its aside and sheet remounts it. Keep the
  // active layout until a numeric buffer has been corrected or cleared.
  const [inspectorLayout, setInspectorLayout] = useState(measuredNarrow);
  if (!hasInvalidNumericDraft && inspectorLayout !== measuredNarrow) {
    setInspectorLayout(measuredNarrow);
  }
  const narrow = hasInvalidNumericDraft ? inspectorLayout : measuredNarrow;
  const actions = useQuery({
    queryKey: ['action-catalog'],
    queryFn: api.listActions,
    retry: false,
    // Каталог нужен и для осмотра опубликованного блока, не только добавления.
    enabled: true,
  });
  const trackedDispatch = useCallback<Dispatch<EditorAction>>(
    (action) => {
      const invalid = [...saveGuards.current].some((entry) => entry.phase === 'numeric');
      if (
        invalid &&
        ['setSelection', 'addNode', 'deleteSelection', 'undo', 'redo'].includes(action.type)
      )
        return;
      if (action.type === 'addNode' && action.kind === 'action' && action.action) {
        const definition = actions.data?.find((item) => item.name === action.action);
        if (definition) {
          renameDispatch({ ...action, inputs: actionDefaults(definition, {}) });
          return;
        }
      }
      renameDispatch(action);
    },
    [renameDispatch, actions.data],
  );

  const secrets = useQuery({
    queryKey: ['secrets'],
    queryFn: api.listSecrets,
    retry: false,
    enabled: !readOnly,
  });

  const launchForm = state.doc.body.launch_form;
  const catalogForms = useCatalogFormSchemas(
    [
      launchForm,
      ...state.doc.body.nodes.filter((node) => node.type === 'form').map((node) => node.form),
    ],
    can('templates.publish'),
  );
  const childCatalog = useChildCatalogData(
    state.doc.body,
    body,
    parentPublished,
    executionManifest,
    can('templates.publish'),
  );
  const lateFormSchemas = buildLateFormSchemas(state.doc.body.nodes, (form) =>
    catalogForms.schemaFor(form),
  );
  const formFields = workspaceFormFields(catalogForms.schemaFor(launchForm));

  const catalog = useMemo(
    () => ({
      options: actions.data,
      pending: actions.isPending,
      error: Boolean(actions.error),
    }),
    [actions.data, actions.isPending, actions.error],
  );
  const secretNames = useMemo(
    () => (secrets.data ?? []).map((secret) => secret.name),
    [secrets.data],
  );

  // Сравнение с телом, прошедшим ту же раскладку: сервер может не присылать
  // `ui`, и наивное сравнение с исходным телом сразу показало бы «изменено».
  const baseline = useMemo(() => docToBody(bodyToDoc(body)), [body]);
  const current = useMemo(() => docToBody(state.doc), [state.doc]);
  const dirty = workspaceDirty(viewOnly, current, baseline, hasPendingOrInvalidDraft);
  const notifyDirty = useEffectEvent((next: boolean) => {
    onDirtyChange?.(next);
  });
  useEffect(() => {
    notifyDirty(dirty);
  }, [dirty]);

  const [paletteOpen, setPaletteOpen] = useState(false);
  const [viewMode, setViewMode] = useState<'diagram' | 'list'>('diagram');
  const [validationRequested, setValidationRequested] = useState(false);
  const localViolations = useMemo(
    () => (validationRequested ? validateGraphBody(current) : []),
    [current, validationRequested],
  );

  const activeViolations = useMemo(() => {
    const server = violations ?? [];
    if (localViolations.length === 0) return server;
    const seen = new Set(server.map((item) => `${item.path}:${item.code}`));
    return [...server, ...localViolations.filter((item) => !seen.has(`${item.path}:${item.code}`))];
  }, [localViolations, violations]);

  const diagnosticSummary = useMemo(
    () => indexViolations(activeViolations, state.doc.body),
    [activeViolations, state.doc.body],
  );
  const diagnosticCount =
    diagnosticSummary.graph.length +
    [...diagnosticSummary.byEdgeIndex.values()].reduce((total, items) => total + items.length, 0) +
    [...diagnosticSummary.byNode.values()].reduce((total, items) => total + items.length, 0);

  const handleValidate = useCallback(() => {
    const found = validateGraphBody(current);
    setValidationRequested(true);
    if (found.length === 0 && (violations ?? []).length === 0) {
      toast.success(t('canvasValidOk'));
      return;
    }
    const first = found[0] ?? violations?.[0];
    if (!first) return;
    const target = parseViolationPath(first.path);
    const node = target.kind === 'node' ? state.doc.body.nodes[target.index] : undefined;
    if (node) {
      trackedDispatch({
        type: 'setSelection',
        selection: { nodeIds: [node.id], edgeIndexes: [] },
      });
    } else if (target.kind === 'edge' && state.doc.body.edges[target.index]) {
      trackedDispatch({
        type: 'setSelection',
        selection: { nodeIds: [], edgeIndexes: [target.index] },
      });
    } else if (first.node_id) {
      trackedDispatch({
        type: 'setSelection',
        selection: { nodeIds: [first.node_id], edgeIndexes: [] },
      });
    }
  }, [current, state.doc.body, t, trackedDispatch, violations]);

  const saveInFlight = useRef<Promise<void> | null>(null);
  const saveEnvironment = useRef<SaveEnvironment>({ body, readOnly, onSave });
  useLayoutEffect(() => {
    saveEnvironment.current = { body, readOnly, onSave };
    return () => {
      saveEnvironment.current = { body, readOnly: true, onSave };
    };
  }, [body, readOnly, onSave]);
  const performSave = useCallback(() => {
    if (saveInFlight.current) return saveInFlight.current;
    if (readOnly || !onSave) return Promise.resolve();
    // A field whose visible value is an uncommitted draft (the block
    // identifier) must commit it first, or veto the save with its already
    // visible reason: a saved body may never contradict the field on screen.
    const submitted = saveEnvironment.current.body;
    const guards = [...saveGuards.current].sort(
      (a, b) => Number(a.phase === 'identity') - Number(b.phase === 'identity'),
    );
    const task = awaitSaveGuards(guards, saveEnvironment, submitted, getBody).finally(() => {
      saveInFlight.current = null;
    });
    saveInFlight.current = task;
    return task;
  }, [onSave, readOnly, getBody]);

  useSaveShortcut(saveEnabled(readOnly, onSave), performSave);

  const blocker = useBlocker({
    shouldBlockFn: () => dirty,
    enableBeforeUnload: () => dirty,
    disabled: viewOnly,
    withResolver: true,
  });

  const { selectedId, hasSelection } = workspaceSelection(state.selection);

  const addBlock = (block: PaletteBlock) => {
    trackedDispatch({
      type: 'addNode',
      kind: block.kind,
      ...(block.action === undefined ? {} : { action: block.action }),
      after: block.after,
    });
  };

  const renameContextValue = useMemo(
    () => ({ ...renameState, rename: requestRename }),
    [renameState, requestRename],
  );

  const inspector = (
    <ChildCatalogProvider value={childCatalog}>
      <SaveGuardContext.Provider value={registerSaveGuard}>
        <RenameNodeContext.Provider value={renameContextValue}>
          <fieldset
            ref={inspectorElement}
            disabled={readOnly || renameState.pending}
            aria-busy={renameState.pending}
            className="m-0 min-w-0 border-0 p-0"
          >
            {renderSchemaNotices({
              pending: catalogForms.pending,
              unavailable: catalogForms.unavailable,
              loadingText: t('inspectorFormReferencesLoading'),
              unavailableText: t('inspectorFormReferencesUnavailable'),
            })}
            <BlockInspector
              selection={state.selection}
              violations={activeViolations}
              body={state.doc.body}
              catalog={catalog}
              secretNames={secretNames}
              formFields={formFields}
              lateFormSchemas={lateFormSchemas}
              dispatch={trackedDispatch}
            />
          </fieldset>
        </RenameNodeContext.Provider>
      </SaveGuardContext.Provider>
    </ChildCatalogProvider>
  );

  const formControl = (
    <ProcessLaunchForm
      processBody={state.doc.body}
      actions={actions.data}
      value={launchForm}
      readOnly={readOnly}
      onChange={(form) => {
        trackedDispatch({ type: 'setLaunchForm', form });
      }}
    />
  );

  const processControls = (
    <div className="flex min-w-0 flex-wrap items-start gap-2">
      {formControl}
      <details className="group/advanced min-w-0">
        <summary className="inline-flex h-9 cursor-pointer list-none items-center gap-1 rounded-md border border-border px-3 text-xs font-medium text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring [&::-webkit-details-marker]:hidden">
          <ChevronRight
            className="size-3.5 shrink-0 text-muted-foreground motion-safe:transition-transform group-open/advanced:rotate-90"
            aria-hidden="true"
          />
          {t('sourceAdvanced')}
        </summary>
        <div className="mt-2 flex min-w-0 flex-wrap items-center gap-2">
          <SaveGuardContext.Provider value={registerSaveGuard}>
            <ProcessExports
              schema={state.doc.body.outputs_schema}
              outputs={state.doc.body.outputs}
              readOnly={readOnly}
              references={(destination) =>
                buildReferences({
                  nodes: state.doc.body.nodes,
                  edges: state.doc.body.edges,
                  start: state.doc.body.start,
                  context: { phase: 'GRAPH_OUTPUT' },
                  catalog: catalog.options,
                  formFields,
                  lateFormSchemas,
                  childOutputSchemas: childCatalog.outputSchemas,
                  destination,
                })
              }
              onChange={(schema, outputs) => {
                trackedDispatch({ type: 'setExports', schema, outputs });
              }}
            />
          </SaveGuardContext.Provider>
          <ProcessNotifications
            value={state.doc.body.notifications}
            readOnly={readOnly}
            onChange={(rules) => {
              trackedDispatch({ type: 'setNotifications', rules });
            }}
          />
        </div>
      </details>
    </div>
  );
  const palettePane =
    !readOnly && paletteOpen && !paletteDialog ? (
      <PalettePane
        catalog={catalog}
        selectedId={selectedId}
        readOnly={readOnly}
        onAdd={addBlock}
        onClose={() => {
          setPaletteOpen(false);
        }}
      />
    ) : null;

  const leaveDialog = (
    <LeaveDialog
      open={blocker.status === 'blocked'}
      t={t}
      onStay={() => {
        blocker.reset?.();
      }}
      onLeave={() => {
        blocker.proceed?.();
      }}
    />
  );

  const toolbarSave =
    onSave && !readOnly
      ? () => {
          void performSave();
        }
      : undefined;
  const saveDisabled = !dirty;
  const showStartGuide = newDraft && !readOnly && !dirty && isStarterDraft(state.doc.body);

  return (
    <div
      ref={workspace}
      aria-busy={saving || renameState.pending}
      className="m-0 flex min-h-0 min-w-0 flex-col gap-2 border-0 p-0"
    >
      {renameState.error ? <p role="alert">{t('inspectorRenameFailed')}</p> : null}
      <fieldset disabled={renameState.pending} className="m-0 min-w-0 border-0 p-0">
        {processControls}
      </fieldset>
      {showStartGuide ? (
        <ProcessStartGuide
          onOpenPalette={() => {
            setPaletteOpen(true);
          }}
        />
      ) : null}
      <WorkspaceStatus readOnly={readOnly} dirty={dirty} saving={saving} />

      {diagnosticCount > 0 ? (
        <section
          aria-label={t('canvasDiagnosticsCount', { count: diagnosticCount })}
          className="flex flex-wrap items-center gap-2 rounded-md border border-danger/30 bg-danger/5 px-3 py-2 text-xs text-danger"
        >
          <span className="inline-flex items-center gap-1 font-semibold">
            <AlertTriangle className="size-3.5 shrink-0" aria-hidden="true" />
            {t('canvasDiagnosticsCount', { count: diagnosticCount })}
          </span>
          {diagnosticSummary.graph.map((item, idx) => (
            <span
              key={`g-${String(idx)}`}
              className="max-w-full rounded bg-card px-2 py-0.5 text-foreground [overflow-wrap:anywhere]"
            >
              {t('canvasGraphDiagnostic')}: {graphViolationLabel(item.code, language)}
            </span>
          ))}
          {[...diagnosticSummary.byNode.entries()].map(([nodeId, items]) => {
            const node = state.doc.body.nodes.find((entry) => entry.id === nodeId);
            const label = node
              ? nodeDisplayLabel(node, language, catalog.options)
              : t('inspectorNodeTitle', { id: nodeId });
            return (
              <button
                key={`n-${nodeId}`}
                type="button"
                className="max-w-full rounded border border-danger/30 bg-card px-2 py-0.5 text-start text-foreground [overflow-wrap:anywhere] hover:border-primary focus-visible:outline-2 focus-visible:outline-ring"
                onClick={() => {
                  trackedDispatch({
                    type: 'setSelection',
                    selection: { nodeIds: [nodeId], edgeIndexes: [] },
                  });
                }}
              >
                {label}: {items.map((item) => graphViolationLabel(item.code, language)).join('; ')}
              </button>
            );
          })}
          {[...diagnosticSummary.byEdgeIndex.entries()].map(([edgeIndex, items]) => (
            <button
              key={`e-${String(edgeIndex)}`}
              type="button"
              className="max-w-full rounded border border-danger/30 bg-card px-2 py-0.5 text-start text-foreground [overflow-wrap:anywhere] hover:border-primary focus-visible:outline-2 focus-visible:outline-ring"
              onClick={() => {
                trackedDispatch({
                  type: 'setSelection',
                  selection: { nodeIds: [], edgeIndexes: [edgeIndex] },
                });
              }}
            >
              {t('canvasEdgeDiagnostic', { row: edgeIndex + 1 })}:{' '}
              {items.map((item) => graphViolationLabel(item.code, language)).join('; ')}
            </button>
          ))}
        </section>
      ) : null}

      <GraphWorkspace
        narrow={narrow}
        readOnly={readOnly}
        viewMode={viewMode}
        onChangeViewMode={setViewMode}
        onValidate={handleValidate}
        onSelectNode={onSelectNode}
        state={state}
        catalog={actions.data}
        dispatch={trackedDispatch}
        violations={activeViolations}
        statuses={statuses}
        renamePending={renameState.pending}
        hasSelection={hasSelection}
        inspector={inspector}
        onSave={toolbarSave}
        saveDisabled={saveDisabled}
        palettePane={palettePane}
        onOpenPalette={() => {
          setPaletteOpen((current) => !current);
        }}
        onCloseInspector={() => {
          trackedDispatch({ type: 'setSelection', selection: emptySelection() });
        }}
      />
      <PaletteDialog
        narrow={paletteDialog || narrow}
        open={!readOnly && paletteOpen}
        catalog={catalog}
        selectedId={selectedId}
        readOnly={readOnly}
        onAdd={addBlock}
        onClose={() => {
          setPaletteOpen(false);
        }}
      />

      {leaveDialog}
    </div>
  );
}
