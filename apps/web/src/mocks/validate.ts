// URM-STUB(api): валидация графа на стороне сервера (422 с violations).
// Мок повторяет коды нарушений из ТЗ.
import type { ProcessBody, Violation } from '@/api/types';
import { schemaObject } from '@/components/forms/schema-model';
import { nodeNameError } from '@/components/urm/canvas/model/node-label';
import { isProcessRetry } from '@/lib/process-graph';
import { actions } from './db';

const NODE_TYPES = new Set(['action', 'condition', 'wait', 'set', 'subflow', 'approval', 'form']);
const ON_FAIL = new Set(['rollback', 'pause', 'continue', 'fail']);
const TOP_LEVEL = new Set([
  'schema_version',
  'launch_form',
  'launch_checks',
  'start',
  'nodes',
  'edges',
]);
const NODE_KEYS = new Set([
  'id',
  'type',
  'name',
  'action',
  'inputs',
  'on_fail',
  'retry',
  'until',
  'values',
  'template',
  'assignees',
  'form',
  'prefill',
  'checks',
  'timeout',
  'ui',
]);
const EDGE_KEYS = new Set(['from', 'to', 'when']);

const REQUIRED_FIELDS: Record<string, string[]> = {
  action: ['action', 'inputs'],
  wait: ['until'],
  set: ['values'],
  subflow: ['template', 'inputs'],
  approval: ['assignees', 'timeout'],
};

type Add = (violation: Violation) => void;
type Graph = Partial<ProcessBody> & Record<string, unknown>;
type Nodes = ProcessBody['nodes'];
type Edges = ProcessBody['edges'];
type Node = Nodes[number];
type Edge = Edges[number];
type ActionDefinition = (typeof actions)[number];

function jinjaOk(value: string): boolean {
  const opens = (value.match(/\{\{/g) ?? []).length;
  const closes = (value.match(/\}\}/g) ?? []).length;
  const blocks = (value.match(/\{%/g) ?? []).length;
  const blockEnds = (value.match(/%\}/g) ?? []).length;
  return opens === closes && blocks === blockEnds;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function validateTopLevel(graph: Graph, add: Add): void {
  for (const key of Object.keys(graph)) {
    if (!TOP_LEVEL.has(key)) {
      add({
        node_id: null,
        code: 'unknown_top_level_key',
        path: `/${key}`,
        message: `Неизвестный ключ «${key}»`,
      });
    }
  }
  if (graph.schema_version !== 1) {
    add({
      node_id: null,
      code: 'schema_version',
      path: '/schema_version',
      message: 'Поддерживается только schema_version = 1',
    });
  }
}

function validateCollections(graph: Graph, add: Add): void {
  if (!Array.isArray(graph.nodes)) {
    add({
      node_id: null,
      code: 'nodes_not_array',
      path: '/nodes',
      message: 'nodes должен быть массивом',
    });
  }
  if (!Array.isArray(graph.edges)) {
    add({
      node_id: null,
      code: 'edges_not_array',
      path: '/edges',
      message: 'edges должен быть массивом',
    });
  }
}

function validateCollectionItems(items: unknown[], codePrefix: 'node' | 'edge', add: Add): void {
  items.forEach((candidate, index) => {
    if (isRecord(candidate)) return;
    const isNode = codePrefix === 'node';
    add({
      node_id: null,
      code: isNode ? 'node_not_object' : 'edge_not_object',
      path: `/${codePrefix}s/${String(index)}`,
      message: isNode ? 'Узел должен быть объектом' : 'Ребро должно быть объектом',
    });
  });
}

function validateNodeId(node: Node, path: string, seen: Set<string>, add: Add): boolean {
  if (typeof node.id !== 'string' || !node.id.trim()) {
    add({
      node_id: null,
      code: 'node_missing_id',
      path: `${path}/id`,
      message: 'У узла нет идентификатора',
    });
    return false;
  }
  if (seen.has(node.id)) {
    add({
      node_id: node.id,
      code: 'duplicate_node_id',
      path: `${path}/id`,
      message: `Повторный идентификатор «${node.id}»`,
    });
  }
  seen.add(node.id);
  return true;
}

function validateNodeType(node: Node, path: string, add: Add): boolean {
  if (!NODE_TYPES.has(node.type)) {
    add({
      node_id: node.id,
      code: 'unknown_node_type',
      path: `${path}/type`,
      message: `Неизвестный тип узла «${node.type}»`,
    });
    return false;
  }
  return true;
}

function validateNodeKeys(node: Node, path: string, add: Add): void {
  for (const key of Object.keys(node)) {
    if (!NODE_KEYS.has(key)) {
      add({
        node_id: node.id,
        code: 'node_unknown_key',
        path: `${path}/${key}`,
        message: `Неизвестное поле «${key}»`,
      });
    }
  }
}

// Совпадает с диагностикой API/worker: код invalid_ui, путь .../ui.
function validateNodeUi(node: Node, path: string, add: Add): void {
  const raw: unknown = node.ui;
  if (raw === undefined) return;
  if (!isRecord(raw)) {
    add({
      node_id: node.id,
      code: 'invalid_ui',
      path: `${path}/ui`,
      message: 'ui должен быть объектом',
    });
    return;
  }
  for (const axis of ['x', 'y'] as const) {
    const value = raw[axis];
    if (typeof value !== 'number' || !Number.isFinite(value)) {
      add({
        node_id: node.id,
        code: 'invalid_ui',
        path: `${path}/ui`,
        message: `ui: поле «${axis}» должно быть числом`,
      });
    }
  }
  for (const key of Object.keys(raw)) {
    if (key !== 'x' && key !== 'y') {
      add({
        node_id: node.id,
        code: 'invalid_ui',
        path: `${path}/ui`,
        message: `ui: неизвестное поле «${key}»`,
      });
    }
  }
}

// Контракт имени: 1..160 кодовых точек, не только пробелы, без управляющих Cc.
function validateNodeName(node: Node, path: string, add: Add): void {
  const raw: unknown = node.name;
  if (raw === undefined) return;
  if (typeof raw !== 'string' || raw === '' || nodeNameError(raw) !== null) {
    add({
      node_id: node.id,
      code: 'invalid_node_name',
      path: `${path}/name`,
      message: 'Название: 1–160 символов без управляющих знаков.',
    });
  }
}

function validateNodeFields(node: Node, path: string, add: Add): void {
  for (const field of REQUIRED_FIELDS[node.type] ?? []) {
    if ((node as unknown as Record<string, unknown>)[field] === undefined) {
      add({
        node_id: node.id,
        code: 'node_missing_field',
        path: `${path}/${field}`,
        message: `Не заполнено поле «${field}»`,
      });
    }
  }
}

function validateActionInputs(node: Node, path: string, add: Add): void {
  const rawInputs: unknown = node.inputs;
  if (rawInputs !== undefined && !isRecord(rawInputs)) {
    add({
      node_id: node.id,
      code: 'field_not_object',
      path: `${path}/inputs`,
      message: 'inputs должен быть объектом',
    });
  }
  if (node.on_fail !== undefined && !ON_FAIL.has(node.on_fail)) {
    add({
      node_id: node.id,
      code: 'invalid_on_fail',
      path: `${path}/on_fail`,
      message: 'Недопустимое значение on_fail',
    });
  }
  if (node.retry !== undefined && !isProcessRetry(node.retry)) {
    add({
      node_id: node.id,
      code: 'invalid_retry',
      path: `${path}/retry`,
      message: 'retry: attempts - положительное целое, backoff - строка или null',
    });
  }
}

function validateActionCatalogInputs(
  node: Node,
  path: string,
  definition: ActionDefinition,
  add: Add,
  secretFormNames: ReadonlySet<string>,
): void {
  for (const input of definition.inputs) {
    const value = node.inputs?.[input.name];
    if (input.required && (value === undefined || value === '')) {
      add({
        node_id: node.id,
        code: 'required_input',
        path: `${path}/inputs/${input.name}`,
        message: `Обязательный вход «${input.name}» не заполнен`,
      });
      continue;
    }
    if (value === undefined) continue;
    const formReference =
      typeof value === 'string' ? /^\{\{\s*form\.(\w+)\s*\}\}$/.exec(value)?.[1] : undefined;
    if (
      input.secret &&
      typeof value === 'string' &&
      !value.startsWith('secret://') &&
      !(formReference && secretFormNames.has(formReference))
    ) {
      add({
        node_id: node.id,
        code: 'secret_literal',
        path: `${path}/inputs/${input.name}`,
        message: `Секретный вход «${input.name}» задаётся только ссылкой на секрет`,
      });
    }
    if (input.type === 'array' && !Array.isArray(value)) {
      add({
        node_id: node.id,
        code: 'input_type',
        path: `${path}/inputs/${input.name}`,
        message: `Вход «${input.name}» должен быть списком`,
      });
    }
  }
}

function validateActionNode(
  node: Node,
  path: string,
  actionNames: Set<string>,
  add: Add,
  secretFormNames: ReadonlySet<string>,
): void {
  validateActionInputs(node, path, add);
  if (node.action && !actionNames.has(node.action)) {
    add({
      node_id: node.id,
      code: 'unknown_action',
      path: `${path}/action`,
      message: `Действие «${node.action}» не предоставлено ни одним плагином`,
    });
  }
  const definition = actions.find((action) => action.name === node.action);
  if (definition) validateActionCatalogInputs(node, path, definition, add, secretFormNames);
}

function validateNodeExpression(node: Node, path: string, add: Add): void {
  if (node.type === 'wait' && Boolean(node.until) && !jinjaOk(node.until ?? '')) {
    add({
      node_id: node.id,
      code: 'expression_syntax',
      path: `${path}/until`,
      message: 'Незакрытое выражение Jinja2',
    });
  }
}

// Определение блока формы: inline-схема или текущее имя в каталоге.
function validateFormNode(node: Node, path: string, add: Add): void {
  const definition = schemaObject(node.form);
  if (!definition) {
    add({
      node_id: node.id,
      code: 'form_definition',
      path: `${path}/form`,
      message: 'Блоку формы нужно определение inline или catalog',
    });
    return;
  }
  if (definition.kind === 'inline') {
    if (!schemaObject(definition.schema)) {
      add({
        node_id: node.id,
        code: 'form_definition',
        path: `${path}/form`,
        message: 'Inline-форма должна нести объект schema',
      });
    }
    return;
  }
  if (definition.kind === 'catalog') {
    const { name } = definition;
    const valid =
      typeof name === 'string' &&
      name.trim() !== '' &&
      Object.keys(definition).every((key) => key === 'kind' || key === 'name');
    if (!valid) {
      add({
        node_id: node.id,
        code: 'form_definition',
        path: `${path}/form`,
        message: 'Catalog-форма требует только имя',
      });
    }
    return;
  }
  add({
    node_id: node.id,
    code: 'form_definition',
    path: `${path}/form`,
    message: 'Форма должна быть inline или catalog',
  });
}

// Литеральная длительность: короткая (30m, 48h) или ISO-8601 (PT72H).
function literalDuration(text: string): boolean {
  return /^\d+[smhd]$/.test(text) || /^P(?=\d|T)[0-9A-Za-z.]+$/.test(text);
}

function validateNodeTimeout(node: Node, path: string, add: Add): void {
  if (node.type !== 'approval' && node.type !== 'form') return;
  if (!node.timeout) return;
  const valid =
    node.type === 'form' ? literalDuration(node.timeout) : /^\d+[smhd]$/.test(node.timeout);
  if (valid) return;
  add({
    node_id: node.id,
    code: 'invalid_timeout',
    path: `${path}/timeout`,
    message: 'timeout вида 30m, 48h, 7d или PT72H',
  });
}

function validateNodes(nodes: Nodes, add: Add, secretFormNames: ReadonlySet<string>): void {
  const seen = new Set<string>();
  const actionNames = new Set(actions.map((action) => action.name));
  nodes.forEach((node, index) => {
    const path = `/nodes/${String(index)}`;
    if (!validateNodeId(node, path, seen, add)) return;
    if (!validateNodeType(node, path, add)) return;
    validateNodeKeys(node, path, add);
    validateNodeUi(node, path, add);
    validateNodeName(node, path, add);
    validateNodeFields(node, path, add);
    if (node.type === 'action') validateActionNode(node, path, actionNames, add, secretFormNames);
    if (node.type === 'form') validateFormNode(node, path, add);
    validateNodeExpression(node, path, add);
    validateNodeTimeout(node, path, add);
  });
}

function validateEdgeKeys(edge: Edge, path: string, add: Add): void {
  for (const key of Object.keys(edge).sort((left, right) => left.localeCompare(right))) {
    if (!EDGE_KEYS.has(key)) {
      add({
        node_id: null,
        code: 'edge_unknown_key',
        path: `${path}/${key.replaceAll('~', '~0').replaceAll('/', '~1')}`,
        message: `Неизвестное поле ребра «${key}»`,
      });
    }
  }
}

function validateEdgeEndpoints(edge: Edge, path: string, ids: Set<string>, add: Add): void {
  if (!ids.has(edge.from)) {
    add({
      node_id: null,
      code: 'unknown_edge_source',
      path: `${path}/from`,
      message: `Нет узла «${edge.from}»`,
    });
  }
  // `to: null` завершает выбранную ветвь; отсутствие или не-строка — нарушение.
  const target: unknown = edge.to;
  if (target === null) return;
  if (typeof target !== 'string' || !ids.has(target)) {
    const described = typeof target === 'string' ? target : JSON.stringify(target);
    add({
      node_id: null,
      code: edgeTargetCode(target),
      path: `${path}/to`,
      message: `Нет узла «${described}»`,
    });
  }
}

function edgeTargetCode(target: unknown): string {
  if (target === undefined) return 'edge_missing_target';
  if (typeof target !== 'string') return 'invalid_edge_to';
  return 'unknown_edge_target';
}

// `when` — необязательное bare-выражение Jinja2; null или отсутствие — ветка по умолчанию.
function validateEdgeWhen(edge: Edge, path: string, add: Add): void {
  const when: unknown = edge.when;
  if (when === undefined || when === null) return;
  if (typeof when !== 'string') {
    add({
      node_id: null,
      code: 'invalid_edge_when',
      path: `${path}/when`,
      message: 'Условие ребра — строка или null',
    });
    return;
  }
  if (when.trim() === '' || when.includes('__') || !jinjaOk(when)) {
    add({
      node_id: null,
      code: 'expression_syntax',
      path: `${path}/when`,
      message: 'Условие ребра — непустое выражение Jinja2',
    });
  }
}

function validateEdges(edges: Edges, ids: Set<string>, add: Add): Edges {
  const parsed: Edges = [];
  edges.forEach((edge, index) => {
    const path = `/edges/${String(index)}`;
    validateEdgeKeys(edge, path, add);
    validateEdgeWhen(edge, path, add);
    validateEdgeEndpoints(edge, path, ids, add);
    if (ids.has(edge.from) && (edge.to === null || ids.has(edge.to))) parsed.push(edge);
  });
  return parsed;
}

function validateConnectivity(graph: Graph, ids: Set<string>, add: Add): void {
  if (!graph.start || !ids.has(graph.start)) {
    add({
      node_id: null,
      code: 'unknown_start',
      path: '/start',
      message: 'Стартовый узел не найден',
    });
  }
}

function buildOutgoing(edges: Edges): Map<string, Edges> {
  const outgoing = new Map<string, Edges>();
  for (const edge of edges) {
    outgoing.set(edge.from, [...(outgoing.get(edge.from) ?? []), edge]);
  }
  return outgoing;
}

function buildIncoming(edges: Edges): Map<string, string[]> {
  const incoming = new Map<string, string[]>();
  for (const edge of edges) {
    if (edge.to === null) continue;
    incoming.set(edge.to, [...(incoming.get(edge.to) ?? []), edge.from]);
  }
  return incoming;
}

function isDefaultEdge(edge: Edge): boolean {
  const when: unknown = edge.when;
  return when === undefined || when === null;
}

// У узла с исходящими связями ровно одна ветка по умолчанию; guards — по порядку.
function validateBranchDefaults(nodes: Nodes, outgoing: Map<string, Edges>, add: Add): void {
  for (const [index, node] of nodes.entries()) {
    const out = outgoing.get(node.id) ?? [];
    // Без исходящих связей ветка завершается после обработки узла.
    if (out.length === 0) continue;
    const defaults = out.filter(isDefaultEdge);
    if (defaults.length !== 1) {
      add({
        node_id: node.id,
        code: defaults.length === 0 ? 'missing_default_edge' : 'multiple_default_edges',
        path: `/nodes/${String(index)}`,
        message: `У узла «${node.id}» должна быть ровно одна связь по умолчанию`,
      });
    }
  }
}

function reachableFrom(start: string, outgoing: Map<string, Edges>): Set<string> {
  const reachable = new Set<string>([start]);
  const queue = [start];
  while (queue.length) {
    const current = queue.shift();
    if (current === undefined) break;
    for (const edge of outgoing.get(current) ?? []) {
      if (edge.to === null) continue;
      if (!reachable.has(edge.to)) {
        reachable.add(edge.to);
        queue.push(edge.to);
      }
    }
  }
  return reachable;
}

function validateReachability(
  graph: Graph,
  nodes: Nodes,
  ids: Set<string>,
  outgoing: Map<string, Edges>,
  add: Add,
): void {
  if (!graph.start || !ids.has(graph.start)) return;
  const reachable = reachableFrom(graph.start, outgoing);
  for (const [index, node] of nodes.entries()) {
    if (!reachable.has(node.id)) {
      add({
        node_id: node.id,
        code: 'unreachable_node',
        path: `/nodes/${String(index)}`,
        message: `Узел «${node.id}» недостижим из начала`,
      });
    }
  }
}

// Узел завершается сам (нет исходящих) или через ветку к `to: null`.
function canReachTerminal(
  nodes: Nodes,
  incoming: Map<string, string[]>,
  outgoing: Map<string, Edges>,
): Set<string> {
  const terminal = new Set<string>();
  for (const node of nodes) {
    const out = outgoing.get(node.id) ?? [];
    if (out.length === 0 || out.some((edge) => edge.to === null)) terminal.add(node.id);
  }
  const queue = [...terminal];
  while (queue.length) {
    const current = queue.shift();
    if (current === undefined) break;
    for (const from of incoming.get(current) ?? []) {
      if (!terminal.has(from)) {
        terminal.add(from);
        queue.push(from);
      }
    }
  }
  return terminal;
}

// Каждый достижимый узел обязан иметь структурный путь к завершению; замкнутый
// цикл без выхода отвергается.
function validateTermination(
  graph: Graph,
  nodes: Nodes,
  ids: Set<string>,
  incoming: Map<string, string[]>,
  outgoing: Map<string, Edges>,
  add: Add,
): void {
  if (!graph.start || !ids.has(graph.start)) return;
  const terminal = canReachTerminal(nodes, incoming, outgoing);
  const reachable = reachableFrom(graph.start, outgoing);
  for (const [index, node] of nodes.entries()) {
    if (reachable.has(node.id) && !terminal.has(node.id)) {
      add({
        node_id: node.id,
        code: 'closed_cycle',
        path: `/nodes/${String(index)}`,
        message: `Узел «${node.id}» не может завершить выполнение`,
      });
    }
  }
}

export function validateBody(body: unknown): Violation[] {
  const violations: Violation[] = [];
  const add: Add = (violation) => violations.push(violation);

  if (!isRecord(body)) {
    return [
      {
        node_id: null,
        code: 'body_not_object',
        path: '',
        message: 'Тело процесса должно быть объектом',
      },
    ];
  }
  const graph = body as Graph;

  validateTopLevel(graph, add);
  validateCollections(graph, add);
  if (violations.some((v) => v.code === 'nodes_not_array' || v.code === 'edges_not_array')) {
    return violations;
  }

  const nodes = graph.nodes ?? [];
  const edges = graph.edges ?? [];
  validateCollectionItems(nodes, 'node', add);
  validateCollectionItems(edges, 'edge', add);
  if (violations.some(({ code }) => code === 'node_not_object' || code === 'edge_not_object'))
    return violations;

  const launch = schemaObject(body.launch_form);
  const schema = launch?.kind === 'inline' ? schemaObject(launch.schema) : undefined;
  const properties = schemaObject(schema?.properties);
  const secretFormNames = new Set(
    Object.entries(properties ?? {}).flatMap(([name, value]) => {
      const field = schemaObject(value);
      return field?.writeOnly === true && field.format === 'password' ? [name] : [];
    }),
  );
  validateNodes(nodes, add, secretFormNames);
  if (violations.some(({ code }) => code === 'node_missing_id')) return violations;

  const ids = new Set(nodes.map((node) => node.id));
  const parsedEdges = validateEdges(edges, ids, add);
  validateConnectivity(graph, ids, add);

  const outgoing = buildOutgoing(parsedEdges);
  validateReachability(graph, nodes, ids, outgoing, add);

  const incoming = buildIncoming(parsedEdges);
  validateTermination(graph, nodes, ids, incoming, outgoing, add);
  validateBranchDefaults(nodes, outgoing, add);
  // Demo mocks check topology only. Jinja/output-binding diagnostics belong
  // to the real API parser; a regex approximation must not authorize a graph.

  return violations;
}
