import type { ActionDefinition } from '@/api';
import {
  fieldValue,
  isObject,
  supportsSchema,
  withDefaults,
} from '@/components/forms/schema-model';

/**
 * Authoring projection for a plugin action's `inputs_schema`.
 *
 * The worker contract (`docs/en/workflows.md`, Action node inputs) reserves
 * the input `source`: a template author writes a **configured source name**
 * (a plain string) or a `{{ form.x }}` binding, and the worker replaces that
 * string with the source's configuration fetched from the internal API. The
 * plugin's Pydantic `inputs_schema` still declares `source` as the
 * configuration object (`LdapConfig`), so rendering the raw schema would ask
 * the author to retype source configuration inside every action node — exactly
 * the configuration the product already owns elsewhere.
 *
 * This projection is that one documented exception, derived from the reserved
 * name and the documented string/binding authoring model, not from an ad-hoc
 * list of field names:
 *
 * - the `source` property is replaced by a string (or template) authoring
 *   field with no connection defaults. Its required flag is carried separately
 *   to the binding control; the schema form renders only other parameters;
 * - the remaining properties keep the plugin schema.
 */

/** The one reserved action input replaced by its authoring shape. */
export const RESERVED_SOURCE_INPUT = 'source';
const PROCESS_NOTICE_ACTIONS = new Set(['access.grant', 'access.adopt', 'access.renew']);

export function hasProcessNoticePolicy(name: string | undefined): boolean {
  return PROCESS_NOTICE_ACTIONS.has(name ?? '');
}

/** JSON-schema of the authoring shape: a source name literal or a `{{ }}` binding. */
const SOURCE_AUTHORING_SCHEMA = { type: 'string' } as const;

/** A schema whose `properties` reflect the authoring shape, or `null` when it does not. */
function projectedSchema(schema: unknown): Record<string, unknown> | null {
  if (!isObject(schema) || !isObject(schema.properties)) return null;
  if (!projectionApplies(schema)) return null;
  return {
    ...schema,
    properties: { ...schema.properties, [RESERVED_SOURCE_INPUT]: SOURCE_AUTHORING_SCHEMA },
    required: Array.isArray(schema.required)
      ? schema.required.filter((key) => key !== RESERVED_SOURCE_INPUT)
      : schema.required,
  };
}

/** True when the action declares the reserved source parameter. */
function projectionApplies(schema: unknown): boolean {
  if (!isObject(schema) || !isObject(schema.properties)) return false;
  return Object.hasOwn(schema.properties, RESERVED_SOURCE_INPUT);
}

export interface ActionInputsProjection {
  /** Schema to hand to `SchemaForm`; `null` when the action has no usable schema. */
  schema: Record<string, unknown> | null;
  /** True when the reserved source is authored through the binding control. */
  sourceAuthoring: boolean;
  sourceRequired: boolean;
}

/**
 * The schema an author sees for one action definition: the plugin schema with
 * the reserved `source` input projected to its documented string authoring
 * shape. `null` means the definition carries no schema this form can render.
 */
export function actionInputsProjection(
  definition: ActionDefinition | undefined,
): ActionInputsProjection {
  const schema = definition?.inputs_schema;
  const projected = projectedSchema(schema);
  if (projected)
    return {
      schema: projected,
      sourceAuthoring: true,
      sourceRequired:
        isObject(schema) &&
        Array.isArray(schema.required) &&
        schema.required.includes(RESERVED_SOURCE_INPUT),
    };
  return {
    schema: isObject(schema) && supportsSchema(schema) ? schema : null,
    sourceAuthoring: false,
    sourceRequired: false,
  };
}

/**
 * Inputs for a freshly chosen action: the schema defaults minus any default for
 * the reserved `source` input, so switching an action never drops a source
 * configuration object into the graph.
 *
 * Preserve a string/binding only when the selected action declares source.
 * Drop inline configuration and stale source keys belonging to another action.
 */
export function actionDefaults(
  definition: ActionDefinition | undefined,
  existing: Record<string, unknown> | undefined,
): Record<string, unknown> {
  const projection = actionInputsProjection(definition);
  if (!projection.schema) return existing ?? {};
  const seeded = withDefaults(projection.schema, {});
  if (hasProcessNoticePolicy(definition?.name) && !Object.hasOwn(seeded, 'notice_policy')) {
    seeded.notice_policy = { stages: [] };
  }
  if (!projection.sourceAuthoring) return seeded;
  const keepSource =
    existing !== undefined && Object.hasOwn(existing, RESERVED_SOURCE_INPUT)
      ? fieldValue(existing, RESERVED_SOURCE_INPUT)
      : undefined;
  const sourceIsAuthoring =
    typeof keepSource === 'string' ||
    (keepSource === undefined && !Object.hasOwn(seeded, RESERVED_SOURCE_INPUT));
  if (!sourceIsAuthoring) {
    return Object.fromEntries(
      Object.entries(seeded).filter(([key]) => key !== RESERVED_SOURCE_INPUT),
    );
  }
  if (keepSource !== undefined) seeded[RESERVED_SOURCE_INPUT] = keepSource;
  return seeded;
}
