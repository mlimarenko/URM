import { useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { Trash2 } from 'lucide-react';
import type { ProcessBody, ProcessNode, Violation } from '@/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { useText } from '@/i18n/messages';
import { useLanguage } from '@/i18n/context';
import { BlockTypeIcon, blockTypeLabel } from '../block-types';
import { NODE_NAME_MAX_LENGTH, nodeDisplayLabel, nodeNameError } from '../model/node-label';
import { buildReferences, nodeReadScope } from './references';
import { NodeDiagnostics } from './field-diagnostics';
import { fieldErrorId } from './field-ids';
import { SaveGuardContext, RenameNodeContext } from './save-guard';
import { ActionInspector } from './action-inspector';
import { ConditionInspector } from './condition-inspector';
import { WaitInspector } from './wait-inspector';
import { SetInspector } from './set-inspector';
import { FormInspector } from './form-inspector';
import { SubflowInspector } from './subflow-inspector';
import { ApprovalInspector, JoinInspector, ParallelInspector } from './structural-inspectors';
import { useChildCatalog } from './child-catalog';
import type {
  ActionCatalog,
  ConditionEdge,
  InspectorSharedProps,
  RunFormField,
  UpdateNode,
} from './types';
import type { EditorAction } from '../model/editor-state';
import type { ReferenceGroup } from './references';

const ID_PATTERN = /^[A-Za-z_]\w*$/;

/** True when the node carries configuration a delete would discard. */
function hasPayload(node: ProcessNode): boolean {
  switch (node.type) {
    case 'action':
      return Boolean(node.action) || Object.keys(node.inputs ?? {}).length > 0;
    case 'condition':
      return false;
    case 'wait':
      return Boolean(node.until);
    case 'set':
      return Object.keys(node.values ?? {}).length > 0;
    case 'subflow':
      return Boolean(node.template);
    case 'approval':
      return (node.assignees ?? '').length > 0 || Boolean(node.timeout);
    case 'form':
      return true;
    case 'parallel':
    case 'join':
      return false;
  }
}

function FieldError({ id, message }: Readonly<{ id: string; message: string | undefined }>) {
  if (!message) return null;
  return (
    <p id={id} role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">
      {message}
    </p>
  );
}

/** Validation message for a draft id, or `undefined` when it is usable. */
function nameErrorMessage(name: string, t: ReturnType<typeof useText>): string | undefined {
  switch (nodeNameError(name)) {
    case 'empty':
      return t('inspectorNameEmpty');
    case 'tooLong':
      return t('inspectorNameTooLong', { max: NODE_NAME_MAX_LENGTH });
    case 'control':
      return t('inspectorNameControl');
    default:
      return undefined;
  }
}

function identifierError(
  draftId: string,
  currentId: string,
  formatOk: boolean,
  taken: boolean,
  t: ReturnType<typeof useText>,
): string | undefined {
  if (draftId === currentId) return undefined;
  if (!formatOk) return t('inspectorIdentifierInvalid');
  if (taken) return t('inspectorIdentifierTaken', { id: draftId });
  return undefined;
}

/**
 * Commit the identity drafts a save must honour: a valid new id/name is written
 * the way Enter writes it, an invalid draft vetoes. The save guard uses this so
 * Ctrl+S never serializes a body that contradicts its visible field.
 */
interface IdentityDraft {
  node: ProcessNode;
  draftId: string;
  draftName: string;
  idError: string | undefined;
  nameError: string | undefined;
  rename: ((id: string, nextId: string, name: string) => Promise<boolean>) | undefined;
  setDraftName: (name: string) => void;
  dispatch: (action: EditorAction) => void;
}

async function commitIdentityDraft(draft: IdentityDraft): Promise<boolean> {
  const { node, draftId, draftName, idError, nameError, rename, setDraftName, dispatch } = draft;
  if ((draftId !== node.id && idError !== undefined) || nameError !== undefined) return false;
  const nextId = draftId !== node.id ? draftId : node.id;
  if (nextId !== node.id) return (await rename?.(node.id, nextId, draftName.trim())) ?? false;
  const trimmed = draftName.trim();
  setDraftName(trimmed);
  if (trimmed !== (node.name ?? '')) {
    dispatch({
      type: 'updateNode',
      id: nextId,
      patch: trimmed === '' ? { name: undefined } : { name: trimmed },
      coalesceKey: `node.${nextId}.name`,
    });
  }
  return true;
}

/** Everything the per-type parameter panel needs; kept out of the component body. */
interface NodePanel {
  node: ProcessNode;
  index: number;
  body: ProcessBody;
  catalog: ActionCatalog;
  secretNames: readonly string[];
  formFields: readonly RunFormField[];
  lateFormSchemas: ReadonlyMap<string, unknown> | undefined;
  fieldViolations: ReadonlyMap<string, readonly Violation[]>;
  update: UpdateNode;
  dispatch: (action: EditorAction) => void;
  references: readonly ReferenceGroup[];
  branchPanel: ReactNode;
  unsupported: ReactNode;
}

function renderNodePanel(panel: NodePanel): ReactNode {
  switch (panel.node.type) {
    case 'action':
      return (
        <ActionInspector
          node={panel.node}
          index={panel.index}
          body={panel.body}
          catalog={panel.catalog}
          secretNames={panel.secretNames}
          formFields={panel.formFields}
          lateFormSchemas={panel.lateFormSchemas}
          fieldViolations={panel.fieldViolations}
          onUpdate={panel.update}
        />
      );
    case 'subflow':
      return (
        <SubflowInspector
          node={panel.node}
          body={panel.body}
          catalog={panel.catalog}
          formFields={panel.formFields}
          lateFormSchemas={panel.lateFormSchemas}
          fieldViolations={panel.fieldViolations}
          onUpdate={panel.update}
        />
      );
    case 'condition':
      return panel.branchPanel;
    case 'wait':
      return (
        <WaitInspector
          node={panel.node}
          index={panel.index}
          references={panel.references}
          fieldViolations={panel.fieldViolations}
          onUpdate={panel.update}
        />
      );
    case 'set':
      return (
        <SetInspector
          node={panel.node}
          index={panel.index}
          references={panel.references}
          fieldViolations={panel.fieldViolations}
          onUpdate={panel.update}
        />
      );
    case 'form':
      return (
        <FormInspector
          key={panel.node.id}
          node={panel.node}
          index={panel.index}
          fieldViolations={panel.fieldViolations}
          onUpdate={panel.update}
          catalog={panel.catalog.options}
          references={panel.references}
          resolvedSchema={panel.lateFormSchemas?.get(panel.node.id)}
        />
      );
    case 'approval':
      return (
        <ApprovalInspector
          node={panel.node}
          index={panel.index}
          references={panel.references}
          fieldViolations={panel.fieldViolations}
          onUpdate={panel.update}
        />
      );
    case 'parallel':
      return <ParallelInspector />;
    case 'join':
      return (
        <JoinInspector
          node={panel.node}
          index={panel.index}
          fieldViolations={panel.fieldViolations}
          onUpdate={panel.update}
        />
      );
    default:
      return panel.unsupported;
  }
}

/**
 * Inspector for one node: identity (with validation), start/delete actions and
 * the per-type parameter panel. All text edits leave as `updateNode` with a
 * field-scoped coalesce key, so a run of keystrokes is one undo step.
 */
export function NodeInspector({
  node,
  index,
  body,
  catalog,
  secretNames,
  formFields,
  lateFormSchemas,
  dispatch,
  nodeViolations,
  fieldViolations,
  edgeViolations,
}: Readonly<
  InspectorSharedProps & {
    node: ProcessNode;
    index: number;
    nodeViolations: readonly Violation[];
    fieldViolations: ReadonlyMap<string, readonly Violation[]>;
    edgeViolations: ReadonlyMap<number, readonly Violation[]>;
  }
>) {
  const t = useText();
  const { language } = useLanguage();
  const { outputSchemas } = useChildCatalog();
  const [draftId, setDraftId] = useState(node.id);
  const [draftName, setDraftName] = useState(node.name ?? '');
  const [draftSource, setDraftSource] = useState({ id: node.id, name: node.name });
  const [confirmOpen, setConfirmOpen] = useState(false);
  const renameState = useContext(RenameNodeContext);
  const idControl = useRef<HTMLInputElement | null>(null);
  useEffect(() => {
    if (!renameState?.pending && renameState?.focusId === node.id) idControl.current?.focus();
  }, [renameState?.focusId, renameState?.pending, node.id]);

  // Reset drafts only when their persisted source changes (including undo).
  if (draftSource.id !== node.id || draftSource.name !== node.name) {
    setDraftSource({ id: node.id, name: node.name });
    if (draftSource.id !== node.id) setDraftId(node.id);
    setDraftName(node.name ?? '');
  }

  const idErrorId = fieldErrorId(node.id, 'id');
  const formatOk = ID_PATTERN.test(draftId) && !draftId.startsWith('__');
  const taken = draftId !== node.id && body.nodes.some((item) => item.id === draftId);
  const idError = identifierError(draftId, node.id, formatOk, taken, t);
  const nameErrorId = fieldErrorId(node.id, 'name');
  const nameError = nameErrorMessage(draftName, t);

  const update: UpdateNode = (patch, coalesceKey) => {
    dispatch({
      type: 'updateNode',
      id: node.id,
      patch,
      ...(coalesceKey === undefined ? {} : { coalesceKey }),
    });
  };

  const commitName = () => {
    if (nameError !== undefined) return;
    const current = node.name ?? '';
    const trimmed = draftName.trim();
    setDraftName(trimmed);
    if (trimmed === current) return;
    update(trimmed === '' ? { name: undefined } : { name: trimmed }, `node.${node.id}.name`);
  };

  const commitRename = () => {
    if (idError === undefined && nameError === undefined && draftId !== node.id) {
      void renameState?.rename(node.id, draftId, draftName.trim());
    }
  };

  // Ctrl+S (and the toolbar Save) must not serialize a body whose identifier or
  // name contradicts its field: commit the valid drafts the way Enter does, or
  // veto the save while the reason stays visible.
  const registerSaveGuard = useContext(SaveGuardContext);
  useEffect(() => {
    if (!registerSaveGuard) return undefined;
    return registerSaveGuard({
      phase: 'identity',
      hasDraft:
        draftId !== node.id ||
        draftName !== (node.name ?? '') ||
        idError !== undefined ||
        nameError !== undefined,
      guard: () =>
        commitIdentityDraft({
          node,
          draftId,
          draftName,
          idError,
          nameError,
          rename: renameState?.rename,
          setDraftName,
          dispatch,
        }),
    });
  }, [
    registerSaveGuard,
    draftId,
    draftName,
    node,
    node.id,
    node.name,
    idError,
    nameError,
    dispatch,
    renameState,
  ]);

  const references = buildReferences({
    ...nodeReadScope(body, node.id, 'NODE_ENTRY'),
    catalog: catalog.options,
    formFields,
    lateFormSchemas,
    childOutputSchemas: outputSchemas,
  });

  const outgoingEdges: ConditionEdge[] = body.edges
    .map((edge, edgeIndex) => ({ edge, edgeIndex }))
    .filter(({ edge }) => edge.from === node.id)
    .map(({ edge, edgeIndex }) => ({
      index: edgeIndex,
      from: edge.from,
      to: edge.to,
      when: edge.when,
    }));

  const incident = body.edges.some((edge) => edge.from === node.id || edge.to === node.id);
  const deleting = incident || hasPayload(node);

  const branchPanel = (
    <ConditionInspector
      nodes={body.nodes}
      catalog={catalog.options}
      node={node}
      index={index}
      edges={outgoingEdges}
      edgeViolations={edgeViolations}
      references={buildReferences({
        ...nodeReadScope(body, node.id, 'EDGE_AFTER_SOURCE'),
        catalog: catalog.options,
        formFields,
        lateFormSchemas,
        childOutputSchemas: outputSchemas,
      })}
      dispatch={dispatch}
    />
  );
  const panel = renderNodePanel({
    node,
    index,
    body,
    catalog,
    secretNames,
    formFields,
    lateFormSchemas,
    fieldViolations,
    update,
    dispatch,
    references,
    branchPanel,
    unsupported: (
      <p role="alert" className="text-xs text-danger">
        {t('inspectorUnsupported')}
      </p>
    ),
  });

  return (
    <div className="space-y-3" aria-label={t('inspectorNodeTitle', { id: node.id })}>
      <header className="flex items-center gap-2">
        <span
          className="grid size-7 shrink-0 place-items-center rounded-md border border-border bg-muted text-muted-foreground"
          aria-hidden="true"
        >
          <BlockTypeIcon type={node.type} className="size-4" />
        </span>
        <div className="min-w-0">
          <p className="truncate text-sm font-medium text-foreground">
            {nodeDisplayLabel(node, language, catalog.options)}
          </p>
          <p className="truncate font-mono text-[11px] text-muted-foreground">
            {node.id} · {blockTypeLabel(node.type, language)}
          </p>
        </div>
      </header>

      <NodeDiagnostics violations={nodeViolations} />

      <label className="block space-y-1">
        <span className="text-xs text-foreground">{t('inspectorDisplayName')}</span>
        <Input
          value={draftName}
          placeholder={nodeDisplayLabel({ ...node, name: undefined }, language, catalog.options)}
          aria-label={t('inspectorDisplayName')}
          aria-invalid={nameError !== undefined}
          aria-describedby={nameError === undefined ? undefined : nameErrorId}
          onChange={(event) => {
            setDraftName(event.target.value);
          }}
          onBlur={commitName}
          onKeyDown={(event) => {
            if (event.key === 'Enter') {
              event.preventDefault();
              commitName();
            }
          }}
        />
        <FieldError id={nameErrorId} message={nameError} />
      </label>

      <label className="block space-y-1">
        <span className="text-xs text-foreground">{t('inspectorIdentifier')}</span>
        <Input
          ref={idControl}
          value={draftId}
          maxLength={80}
          aria-label={t('inspectorIdentifier')}
          aria-invalid={idError !== undefined}
          aria-describedby={idError === undefined && !renameState?.error ? undefined : idErrorId}
          onChange={(event) => {
            setDraftId(event.target.value);
          }}
          onBlur={commitRename}
          onKeyDown={(event) => {
            if (event.key === 'Enter') {
              event.preventDefault();
              commitRename();
            }
          }}
        />
        {renameState?.pending ? (
          <output className="block text-xs text-muted-foreground">
            {t('inspectorRenamePending')}
          </output>
        ) : null}
        <FieldError
          id={idErrorId}
          message={idError ?? (renameState?.error ? t('inspectorRenameFailed') : undefined)}
        />
      </label>

      <div className="flex flex-wrap gap-2">
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={body.start === node.id}
          onClick={() => {
            dispatch({ type: 'setStart', id: node.id });
          }}
        >
          {body.start === node.id ? t('inspectorIsStart') : t('inspectorSetStart')}
        </Button>
        <Button
          type="button"
          size="sm"
          variant="outline"
          className="text-danger"
          onClick={() => {
            if (deleting) setConfirmOpen(true);
            else {
              dispatch({
                type: 'setSelection',
                selection: { nodeIds: [node.id], edgeIndexes: [] },
              });
              dispatch({ type: 'deleteSelection' });
            }
          }}
        >
          <Trash2 className="size-4" aria-hidden="true" />
          {t('inspectorDelete')}
        </Button>
      </div>

      <Dialog open={confirmOpen} onOpenChange={setConfirmOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t('inspectorDeleteTitle', { id: node.id })}</DialogTitle>
            <DialogDescription>
              {t('inspectorDeleteDescription', { id: node.id })}
            </DialogDescription>
          </DialogHeader>
          <div className="flex justify-end gap-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() => {
                setConfirmOpen(false);
              }}
            >
              {t('cancel')}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="destructive"
              onClick={() => {
                setConfirmOpen(false);
                dispatch({
                  type: 'setSelection',
                  selection: { nodeIds: [node.id], edgeIndexes: [] },
                });
                dispatch({ type: 'deleteSelection' });
              }}
            >
              {t('inspectorDeleteConfirm')}
            </Button>
          </div>
        </DialogContent>
      </Dialog>

      {panel}
      {node.type !== 'condition' ? branchPanel : null}
    </div>
  );
}
