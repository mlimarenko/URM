import type { ProcessBody, Violation } from '@/api';
import type { Language } from '@/i18n/context';
import { translate, type MessageKey } from '@/i18n/messages';
import { graphDiagnosticLabel } from '@/lib/vocabulary';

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

/** Local validator codes reuse the product's existing diagnostic copy. */
const LOCAL_DIAGNOSTIC_KEYS: Record<string, MessageKey> = {
  'graph.empty': 'graphNodesInvalid',
  'graph.start_missing': 'graphStartUnknown',
  'graph.unreachable': 'graphNodeUnreachable',
  'edge.self_loop': 'canvasConnectSelf',
  'edge.unknown_endpoint': 'graphEdgeInvalid',
  'node.missing_action': 'graphActionUnknown',
  'node.missing_until': 'graphRequiredParameter',
  'node.missing_template': 'graphRequiredParameter',
  'node.missing_assignees': 'graphRequiredParameter',
  'node.parallel_branches': 'graphParameterInvalid',
  'node.join_branches': 'graphParameterInvalid',
};

/** Localize stable client and API violation codes, never raw message content. */
export function graphViolationLabel(code: string, language: Language = 'ru'): string {
  const key = Object.hasOwn(LOCAL_DIAGNOSTIC_KEYS, code) ? LOCAL_DIAGNOSTIC_KEYS[code] : undefined;
  return key ? translate(key, language) : graphDiagnosticLabel(code, language);
}

/** Fast client-side structural checks surfaced immediately alongside API violations. */
export function validateGraphBody(body: ProcessBody): Violation[] {
  const result: Violation[] = [];
  const byId = new Map(body.nodes.map((node, index) => [node.id, { node, index }]));
  if (body.nodes.length === 0) {
    result.push({
      code: 'graph.empty',
      path: '/nodes',
      message: 'Граф не содержит ни одного шага.',
    });
    return result;
  }
  if (!byId.has(body.start)) {
    result.push({
      code: 'graph.start_missing',
      path: '/start',
      message: `Стартовый узел "${body.start}" не найден.`,
    });
  } else {
    const outgoing = new Map<string, string[]>();
    for (const edge of body.edges) {
      if (edge.to === null) continue;
      const targets = outgoing.get(edge.from) ?? [];
      targets.push(edge.to);
      outgoing.set(edge.from, targets);
    }
    const reachable = new Set<string>([body.start]);
    const queue = [body.start];
    while (queue.length > 0) {
      const current = queue.shift();
      if (!current) continue;
      for (const next of outgoing.get(current) ?? []) {
        if (!reachable.has(next)) {
          reachable.add(next);
          queue.push(next);
        }
      }
    }
    body.nodes.forEach((node, index) => {
      if (!reachable.has(node.id)) {
        result.push({
          node_id: node.id,
          code: 'graph.unreachable',
          path: `/nodes/${String(index)}`,
          message: `Узел "${node.id}" недостижим от старта.`,
        });
      }
    });
  }
  const incomingCounts = new Map<string, number>();
  const outgoingCounts = new Map<string, number>();
  body.edges.forEach((edge, index) => {
    if (edge.from === edge.to) {
      result.push({
        node_id: edge.from,
        code: 'edge.self_loop',
        path: `/edges/${String(index)}`,
        message: `Связь #${String(index + 1)} ссылается сама на себя.`,
      });
    }
    if (!byId.has(edge.from) || (edge.to !== null && !byId.has(edge.to))) {
      result.push({
        code: 'edge.unknown_endpoint',
        path: `/edges/${String(index)}`,
        message: `Связь #${String(index + 1)} ведёт к несуществующему узлу.`,
      });
    }
    outgoingCounts.set(edge.from, (outgoingCounts.get(edge.from) ?? 0) + 1);
    if (edge.to !== null) incomingCounts.set(edge.to, (incomingCounts.get(edge.to) ?? 0) + 1);
  });
  body.nodes.forEach((node, index) => {
    if (node.type === 'action' && !node.action?.trim()) {
      result.push({
        node_id: node.id,
        code: 'node.missing_action',
        path: `/nodes/${String(index)}/action`,
        message: `Узел "${node.id}": выберите действие.`,
      });
    } else if (node.type === 'wait' && !node.until?.trim()) {
      result.push({
        node_id: node.id,
        code: 'node.missing_until',
        path: `/nodes/${String(index)}/until`,
        message: `Узел "${node.id}": укажите условие ожидания.`,
      });
    } else if (node.type === 'subflow' && !node.template?.trim()) {
      result.push({
        node_id: node.id,
        code: 'node.missing_template',
        path: `/nodes/${String(index)}/template`,
        message: `Узел "${node.id}": выберите подпроцесс.`,
      });
    } else if (node.type === 'approval' && !node.assignees?.trim()) {
      result.push({
        node_id: node.id,
        code: 'node.missing_assignees',
        path: `/nodes/${String(index)}/assignees`,
        message: `Узел "${node.id}": укажите согласующих.`,
      });
    } else if (node.type === 'parallel' && (outgoingCounts.get(node.id) ?? 0) < 2) {
      result.push({
        node_id: node.id,
        code: 'node.parallel_branches',
        path: `/nodes/${String(index)}`,
        message: `Параллельный узел "${node.id}" должен иметь минимум 2 исходящие ветви.`,
      });
    } else if (node.type === 'join' && (incomingCounts.get(node.id) ?? 0) < 2) {
      result.push({
        node_id: node.id,
        code: 'node.join_branches',
        path: `/nodes/${String(index)}`,
        message: `Узел слияния "${node.id}" должен принимать минимум 2 ветви.`,
      });
    }
  });
  return result;
}
