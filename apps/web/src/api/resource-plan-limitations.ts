/** The closed set of plan limitations the browser understands. An unknown
 * value is refused rather than rendered as arbitrary provider text. */
export const RESOURCE_PLAN_LIMITATIONS = [
  'external_writer_race',
  'destination_parent_metadata',
] as const;

export type KnownResourcePlanLimitation = (typeof RESOURCE_PLAN_LIMITATIONS)[number];

export function isResourcePlanLimitation(value: unknown): value is KnownResourcePlanLimitation {
  return (
    typeof value === 'string' && (RESOURCE_PLAN_LIMITATIONS as readonly string[]).includes(value)
  );
}
