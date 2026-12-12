[Documentation](README.md) · [Русский](../ru/architecture.md)

# Architecture and product model

URM links a person's accounts across connected systems and executes an
organization's workflows: account creation, approvals, access grants and
revocation. External directories remain responsible for users, groups and
memberships. URM does not replace a directory, IdP or HR system. One installation
serves one organization.

## Components

```text
Browser ── HTTPS / JSON / SSE ── API ── Postgres
                                 │
                          Temporal / internal API
                                 │
                               worker
                                 │
                       trusted Python plugins
                                 │
                        LDAP / AD / REST / SMTP
```

| Component | Responsibility |
| --- | --- |
| `apps/api` | Rust control plane: authentication, authority, inventory, secrets, workflow publication, accepted snapshots, history and audit; serves the SPA |
| `apps/web` | React portal and graph editor; obtains schemas and capabilities from the API |
| `apps/worker` | Python graph interpreter in Temporal and provider activities; performs external integration calls |
| Postgres | URM state; stores Temporal data separately |
| Temporal | Durable execution, timers, retries and workflow recovery |

The API alone owns the application database. Workers obtain secrets and report
results through the internal API, not SQL. Worker plugins call directories,
mail services and other sources. OIDC authentication and Temporal management
belong to the control plane, not source connectors.

## Entities

| Entity | Meaning |
| --- | --- |
| Principal | URM actor: an `identity_provider` / `subject` pair with live roles and permissions |
| Source | Provider instance with a `kind`, configuration and secret references |
| Person | A person linking accounts from sources |
| Account / directory group | Synchronized projection of an external object |
| Resource | Live provider object identified by source, type and immutable `external_id` |
| Access grant | An obligation to manage one membership, with ownership and optional expiry |
| Template / form | Current named definition with a revision and publication state |
| Template run request | Accepted request with immutable graph, forms, variables and executable pins |
| Run / step | Execution history, attempts, waits and results |

The people inventory is not a resource live read. DN, name and path may change;
they never replace immutable identity. Observed membership does not
automatically become a managed grant.

Authors edit the current workflow. Publication checks the graph and pins forms,
actions, schemas and plugin content. An accepted run uses its snapshot, not a
later draft. Changed authority may prevent admission of the next step, but does
not undo an external effect that has already completed.

## Decisions

Identifiers remain available for source references. This table describes
current boundaries, not a roadmap.

| ID | Decision and reason |
| --- | --- |
| D-1 | Temporal runs Python workflows; there is no separate custom execution engine |
| D-2 | Only the API changes the application database: one schema and authorization boundary |
| D-3 | The worker evaluates sandboxed Jinja2 expressions; the API has no second interpreter |
| D-4 | Operators install trusted plugins; the UI does not upload executable code |
| D-5 | Installation keys encrypt secrets in Postgres; workflows pass references |
| D-6 | AD and OpenLDAP are `directory.ldap` dialects, but supported operations may differ |
| D-7 | Current definitions are separate from immutable snapshots of accepted runs |
| D-8 | Graphs use `nodes` / `edges` / `when`; URM owns its editor |
| D-10 | OIDC or an explicitly configured local administrator; the API recalculates authority |
| D-11 | URM code is MIT-licensed; third-party terms remain separate |
| D-12 | The API serves the SPA; a separate web server is optional |
| D-13 | Resources extend Provider; the UI and workflows share the managed-operation owner |
| D-14 | API tokens and MCP share authorization and the resource-operation owner |

Practical contracts: [workflows](workflows.md), [forms](forms.md),
[access](access.md), [resources](resources.md), [connectors](connectors.md).
