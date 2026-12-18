import type { ProcessBody } from '@/api';
import { schemaObject } from '@/components/forms/schema-model';

const NODE_TYPES = new Set([
  'action',
  'condition',
  'wait',
  'set',
  'subflow',
  'approval',
  'form',
  'parallel',
  'join',
]);

export function isProcessRetry(value: unknown): boolean {
  const retry = schemaObject(value);
  return (
    retry !== null &&
    Object.keys(retry).every((key) => key === 'attempts' || key === 'backoff') &&
    (retry.attempts === undefined ||
      (typeof retry.attempts === 'number' &&
        Number.isInteger(retry.attempts) &&
        retry.attempts > 0)) &&
    (retry.backoff === undefined || retry.backoff === null || typeof retry.backoff === 'string')
  );
}

function isValidNodeProperties(node: Record<string, unknown>): boolean {
  if (
    ['name', 'action', 'until', 'template', 'assignees', 'timeout'].some(
      (key) => Object.hasOwn(node, key) && typeof node[key] !== 'string',
    )
  )
    return false;
  if (['inputs', 'values'].some((key) => Object.hasOwn(node, key) && !schemaObject(node[key])))
    return false;
  if (
    node.on_fail !== undefined &&
    (typeof node.on_fail !== 'string' ||
      !['rollback', 'pause', 'continue', 'fail'].includes(node.on_fail))
  )
    return false;
  if (node.retry !== undefined && !isProcessRetry(node.retry)) return false;
  const ui = schemaObject(node.ui);
  if (node.ui !== undefined && (!ui || typeof ui.x !== 'number' || typeof ui.y !== 'number'))
    return false;
  if (node.wait_for !== undefined && node.wait_for !== 'all') return false;
  return !(node.form !== undefined && !currentLaunchForm(node.form));
}

function isValidProcessNode(value: unknown): boolean {
  const node = schemaObject(value);
  if (!node || typeof node.id !== 'string' || typeof node.type !== 'string') return false;
  if (!NODE_TYPES.has(node.type) || Object.hasOwn(node, 'expr')) return false;
  return isValidNodeProperties(node);
}

function isValidProcessEdge(value: unknown): boolean {
  const edge = schemaObject(value);
  if (!edge || typeof edge.from !== 'string') return false;
  if (Object.hasOwn(edge, 'when') && typeof edge.when !== 'string') return false;
  return Object.hasOwn(edge, 'to') && (edge.to === null || typeof edge.to === 'string');
}

/** Wire shape only: an unsaved transform must not require publication readiness. */
export function isProcessBody(body: unknown): body is ProcessBody {
  const root = schemaObject(body);
  if (root?.schema_version !== 1 || typeof root.start !== 'string') return false;
  if (!Array.isArray(root.nodes) || !Array.isArray(root.edges)) return false;
  if (!root.nodes.every(isValidProcessNode)) return false;
  if (root.launch_form !== undefined && !currentLaunchForm(root.launch_form)) return false;
  if (root.outputs !== undefined && !schemaObject(root.outputs)) return false;
  if (root.outputs_schema !== undefined && !schemaObject(root.outputs_schema)) return false;
  if (
    root.notifications !== undefined &&
    (!Array.isArray(root.notifications) || !root.notifications.every(currentNotification))
  )
    return false;
  return root.edges.every(isValidProcessEdge);
}

/** Canonical editor topology, not action/catalog or publication validation. */
export function isCurrentProcessGraph(body: unknown): body is ProcessBody {
  if (!isProcessBody(body) || body.nodes.length === 0) return false;
  const ids = new Set(body.nodes.map((node) => node.id));
  return (
    ids.size === body.nodes.length &&
    !ids.has('') &&
    ids.has(body.start) &&
    body.edges.every((edge) => ids.has(edge.from) && (edge.to === null || ids.has(edge.to)))
  );
}

function currentLaunchForm(value: unknown): boolean {
  const form = schemaObject(value);
  return form?.kind === 'inline'
    ? schemaObject(form.schema) !== null
    : form?.kind === 'catalog' && typeof form.name === 'string' && !Object.hasOwn(form, 'version');
}

function stringArray(value: unknown): boolean {
  return Array.isArray(value) && value.every((entry) => typeof entry === 'string');
}

function currentNotification(value: unknown): boolean {
  const rule = schemaObject(value);
  if (
    !rule ||
    typeof rule.id !== 'string' ||
    typeof rule.subject !== 'string' ||
    typeof rule.body !== 'string' ||
    !['run.succeeded', 'run.failed', 'run.canceled'].includes(String(rule.event))
  )
    return false;
  const recipients = schemaObject(rule.recipients);
  if (
    rule.recipients !== undefined &&
    (!recipients ||
      (recipients.initiator !== undefined && typeof recipients.initiator !== 'boolean') ||
      (recipients.principal_ids !== undefined && !stringArray(recipients.principal_ids)))
  )
    return false;
  if (
    rule.channels !== undefined &&
    (!Array.isArray(rule.channels) ||
      !rule.channels.every((channel) => channel === 'portal' || channel === 'smtp'))
  )
    return false;
  const smtp = schemaObject(rule.smtp);
  return (
    rule.smtp === undefined ||
    (smtp !== null && typeof smtp.source_id === 'string' && stringArray(smtp.recipients))
  );
}
