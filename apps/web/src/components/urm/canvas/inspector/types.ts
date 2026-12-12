import type { ActionDefinition, ProcessBody, ProcessNode, Violation } from '@/api';
import type { EditorAction } from '../model/editor-state';
import type { ReferenceGroup } from './references';

/**
 * Inspector props. The panel is presentational: the canvas shell owns the
 * queries (`api.listActions`, `api.listSecrets`, the template run form) and the
 * editor state, and passes the resolved data in. Every edit leaves as an
 * `EditorAction`, so undo/redo and coalescing stay in one place — the model.
 */

/** Action catalog query state, resolved by the shell. */
export interface ActionCatalog {
  options: ActionDefinition[] | undefined;
  pending: boolean;
  error: boolean;
}

/** One entry of the template run form (`GET /api/templates/{name}/run-form`). */
export interface RunFormField {
  name: string;
  secret: boolean;
  schema?: Record<string, unknown> | undefined;
  bindingSchema?: Record<string, unknown> | undefined;
  schemaRoot?: Record<string, unknown> | undefined;
  present?: boolean;
}

/** Fields every inspector panel reads from the shell. */
export interface InspectorSharedProps {
  body: ProcessBody;
  catalog: ActionCatalog;
  secretNames: readonly string[];
  formFields: readonly RunFormField[];
  lateFormSchemas?: ReadonlyMap<string, unknown> | undefined;
  dispatch: (action: EditorAction) => void;
}

/** Graph and edit context shared by outgoing-branch and selected-edge inspectors. */
export interface BranchInspectorContext {
  nodes: readonly ProcessNode[];
  catalog?: readonly ActionDefinition[] | undefined;
  references: readonly ReferenceGroup[];
  dispatch: (action: EditorAction) => void;
}

export interface InspectorEdge {
  from: string;
  to: string | null;
  when?: string | undefined;
}

export interface ConditionEdge extends InspectorEdge {
  /** Position in body.edges; edits and diagnostics address this index. */
  index: number;
}

/** A single node edit; `coalesceKey` makes successive keystrokes one undo step. */
export type UpdateNode = (
  patch: Extract<EditorAction, { type: 'updateNode' }>['patch'],
  coalesceKey?: string,
) => void;

/** Props of a per-kind node panel that reads only the node and its references. */
export interface NodePanelProps {
  node: ProcessNode;
  index: number;
  references: readonly ReferenceGroup[];
  fieldViolations: ReadonlyMap<string, readonly Violation[]>;
  onUpdate: UpdateNode;
}
