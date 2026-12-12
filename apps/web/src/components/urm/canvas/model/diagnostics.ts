import type { ProcessBody, Violation } from '@/api';

/**
 * Where a violation points, decoded from its JSON-Pointer address. Node and
 * edge positions are the 0-based indexes in `body.nodes` / `body.edges`, the
 * same indexes the API validator emits.
 */
export type ViolationTarget =
  | { kind: 'graph' }
  | { kind: 'nodes' }
  | { kind: 'edges' }
  | { kind: 'node'; index: number; field?: string }
  | { kind: 'edge'; index: number; field?: string };

export interface ViolationIndex {
  /** Violations bound to a rendered node, keyed by node id. */
  byNode: Map<string, Violation[]>;
  /** Violations bound to an edge, keyed by edge position. */
  byEdgeIndex: Map<number, Violation[]>;
  /** Node id -> relative JSON-Pointer path (e.g. `inputs/name`) -> violations. */
  byField: Map<string, Map<string, Violation[]>>;
  /** Violations with no node or edge to attach to. */
  graph: Violation[];
}

function decodeToken(token: string): string {
  return token.replaceAll('~1', '/').replaceAll('~0', '~');
}

function numericToken(token: string | undefined): number | null {
  if (token === undefined || !/^\d+$/.test(token)) return null;
  return Number(token);
}

/** Canonical lossless field key: dots, slashes and tildes never alias nesting. */
export function fieldPathKey(path: readonly string[]): string {
  return path.map((key) => key.replaceAll('~', '~0').replaceAll('/', '~1')).join('/');
}

/** Decode a JSON-Pointer address into the target it names. */
export function parseViolationPath(path: string): ViolationTarget {
  const tokens = path.split('/').slice(1).map(decodeToken);
  const head = tokens[0];
  const index = numericToken(tokens[1]);
  const field = tokens.length > 2 ? fieldPathKey(tokens.slice(2)) : '';

  if (head === 'nodes' && index !== null) {
    return field ? { kind: 'node', index, field } : { kind: 'node', index };
  }
  if (head === 'edges' && index !== null) {
    return field ? { kind: 'edge', index, field } : { kind: 'edge', index };
  }
  if (head === 'nodes') return { kind: 'nodes' };
  if (head === 'edges') return { kind: 'edges' };
  return { kind: 'graph' };
}

function add<K>(map: Map<K, Violation[]>, key: K, violation: Violation): void {
  const list = map.get(key);
  if (list) list.push(violation);
  else map.set(key, [violation]);
}

function addFieldViolation(
  byField: Map<string, Map<string, Violation[]>>,
  nodeId: string,
  field: string,
  violation: Violation,
): void {
  let fields = byField.get(nodeId);
  if (!fields) {
    fields = new Map();
    byField.set(nodeId, fields);
  }
  add(fields, field, violation);
}

/** Bind a node-targeted violation; false when the pointer names no node. */
function bindNodeViolation(
  target: Extract<ViolationTarget, { kind: 'node' }>,
  violation: Violation,
  body: ProcessBody,
  byNode: Map<string, Violation[]>,
  byField: Map<string, Map<string, Violation[]>>,
): boolean {
  const node = body.nodes[target.index];
  if (!node) return false;
  add(byNode, node.id, violation);
  if (target.field) addFieldViolation(byField, node.id, target.field, violation);
  return true;
}

/**
 * Group violations by the node, edge and field they address. A pointer that
 * resolves to a node wins; otherwise a violation's own `node_id` binds it
 * (that is how node-level rules with a graph-level pointer are attached);
 * anything left is graph-level.
 */
export function indexViolations(
  violations: readonly Violation[],
  body: ProcessBody,
): ViolationIndex {
  const byNode = new Map<string, Violation[]>();
  const byEdgeIndex = new Map<number, Violation[]>();
  const byField = new Map<string, Map<string, Violation[]>>();
  const graph: Violation[] = [];

  for (const violation of violations) {
    const target = parseViolationPath(violation.path);
    if (target.kind === 'node' && bindNodeViolation(target, violation, body, byNode, byField)) {
      continue;
    }
    if (target.kind === 'edge' && body.edges[target.index]) {
      add(byEdgeIndex, target.index, violation);
      continue;
    }
    if (violation.node_id) {
      add(byNode, violation.node_id, violation);
      continue;
    }
    graph.push(violation);
  }

  return { byNode, byEdgeIndex, byField, graph };
}
