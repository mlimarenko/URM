// One source of truth for the synthetic OIDC groups and their distinct
// Postgres roles. Only the isolated e2e Keycloak realm and database use these.
export const AMBIGUOUS_ROLE_MAPPINGS = [
  { group: 'e2e-urm138-first', role: 'e2e-urm138-scheduler', permission: 'schedules.manage' },
  { group: 'e2e-urm138-second', role: 'e2e-urm138-auditor', permission: 'audit.read' },
];
