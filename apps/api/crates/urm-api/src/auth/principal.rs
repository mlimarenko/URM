//! Durable verified evidence and live authorization, independent of browser sessions.

#[cfg(test)]
#[path = "principal_tests.rs"]
mod tests;

use sqlx::{PgPool, Row as _};
use uuid::Uuid;

use super::{AuthError, SESSION_PRINCIPAL_ID, local};
use tower_sessions::Session;

pub(super) const ROLE_PRIORITY: [&str; 3] = ["urm-admin", "urm-operator", "urm-readonly"];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RoleResolution {
    Unmapped,
    Granted(String),
    Ambiguous,
}

fn select_role(matched: &[String]) -> RoleResolution {
    if let Some(role) = ROLE_PRIORITY.iter().find(|role| matched.iter().any(|name| name == *role)) {
        return RoleResolution::Granted((*role).to_owned());
    }
    match matched.first() {
        None => RoleResolution::Unmapped,
        Some(first) if matched.iter().all(|role| role == first) => {
            RoleResolution::Granted(first.clone())
        }
        Some(_) => RoleResolution::Ambiguous,
    }
}

#[cfg(test)]
pub(crate) async fn resolve_role(
    pool: &PgPool,
    groups: &[String],
) -> Result<RoleResolution, String> {
    if groups.is_empty() {
        return Ok(RoleResolution::Unmapped);
    }
    let matched: Vec<String> = sqlx::query_scalar("select r.name from group_role_mapping m join role r on r.id=m.role_id where m.group_name=any($1)")
        .bind(groups).fetch_all(pool).await.map_err(|error| error.to_string())?;
    Ok(select_role(&matched))
}

/// One request's immutable authorization snapshot, not a cached capability.
#[derive(Debug, Clone)]
pub struct PrincipalAuthorization {
    /// Stable identity/provenance key.
    pub principal_id: Uuid,
    /// Live role; verified but unmapped/ambiguous evidence has no role.
    pub role: Option<String>,
    /// Ordered effective permissions from the same database snapshot.
    pub permissions: Vec<String>,
    /// Revision of verified identity evidence, not the RBAC catalog revision.
    pub evidence_revision: i64,
    pub(crate) subject: String,
    pub(crate) display_name: String,
    pub(crate) execution_authority: ExecutionAuthority,
}

/// The ceiling belongs to the accepted request, not to a published process.
#[derive(Debug, Clone)]
pub(crate) enum ExecutionAuthority {
    Principal,
    ApiToken { token_id: Uuid, permission_ceiling: Vec<String> },
}

impl ExecutionAuthority {
    pub(crate) fn from_columns(
        token: Option<Uuid>,
        ceiling: Option<Vec<String>>,
    ) -> Result<Self, sqlx::Error> {
        match (token, ceiling) {
            (None, None) => Ok(Self::Principal),
            (Some(token_id), Some(permission_ceiling))
                if !permission_ceiling.is_empty()
                    && permission_ceiling
                        .iter()
                        .all(|permission| !permission.trim().is_empty()) =>
            {
                Ok(Self::ApiToken { token_id, permission_ceiling })
            }
            _ => Err(sqlx::Error::Protocol("invalid persisted execution authority".to_owned())),
        }
    }

    pub(crate) fn columns(&self) -> (Option<Uuid>, Option<&[String]>) {
        match self {
            Self::Principal => (None, None),
            Self::ApiToken { token_id, permission_ceiling } => {
                (Some(*token_id), Some(permission_ceiling))
            }
        }
    }
}

pub(crate) async fn resolve_request_authorization(
    connection: &mut sqlx::PgConnection,
    context: AuthorizationContext<'_>,
    request_id: Uuid,
) -> Result<Option<PrincipalAuthorization>, sqlx::Error> {
    let row = sqlx::query("select requested_by_principal_id, authority_token_id, authority_permission_ceiling from template_run_request where id=$1")
        .bind(request_id).fetch_optional(&mut *connection).await?;
    let Some(row) = row else { return Ok(None) };
    let authority = ExecutionAuthority::from_columns(
        row.get("authority_token_id"),
        row.get("authority_permission_ceiling"),
    )?;
    resolve_execution_authorization(
        connection,
        context,
        row.get("requested_by_principal_id"),
        &authority,
    )
    .await
}

/// Non-secret deployment identity context; constructed only by `AuthState`.
#[derive(Debug, Clone, Copy)]
pub struct AuthorizationContext<'a> {
    pub(super) issuer: Option<&'a str>,
    pub(super) local_enabled: bool,
}

impl PrincipalAuthorization {
    /// Checks a permission against this snapshot.
    #[must_use]
    pub fn holds(&self, permission: &str) -> bool {
        self.permissions.iter().any(|name| name == permission)
    }
}

/// Resolves verified identity evidence and live RBAC in one SQL statement snapshot.
/// No session, historical actor or administrator default can supply missing evidence.
/// Transactional callers pass their held connection so authorization does not
/// acquire a second pool connection while domain locks are held.
///
/// # Errors
/// Returns a database error if the snapshot cannot be read. `None` requires reauthentication.
pub async fn resolve_principal_authorization<'e, E>(
    executor: E,
    context: AuthorizationContext<'_>,
    principal_id: Uuid,
) -> Result<Option<PrincipalAuthorization>, sqlx::Error>
where
    E: sqlx::PgExecutor<'e>,
{
    resolve_snapshot(executor, context, principal_id, false, None, &ExecutionAuthority::Principal)
        .await
}

pub(crate) async fn resolve_execution_authorization<'e, E>(
    executor: E,
    context: AuthorizationContext<'_>,
    principal_id: Uuid,
    authority: &ExecutionAuthority,
) -> Result<Option<PrincipalAuthorization>, sqlx::Error>
where
    E: sqlx::PgExecutor<'e>,
{
    resolve_snapshot(executor, context, principal_id, false, None, authority).await
}

async fn resolve_snapshot<'e, E>(
    executor: E,
    context: AuthorizationContext<'_>,
    principal_id: Uuid,
    browser: bool,
    browser_version: Option<&str>,
    authority: &ExecutionAuthority,
) -> Result<Option<PrincipalAuthorization>, sqlx::Error>
where
    E: sqlx::PgExecutor<'e>,
{
    let row = sqlx::query(
        "select p.*, \
         coalesce((select jsonb_object_agg(r.name, coalesce((select jsonb_agg(pm.name order by pm.name) from role_permission rp join permission pm on pm.id=rp.permission_id where rp.role_id=r.id),'[]'::jsonb)) from role r where \
           (p.identity_provider='local' and r.name='urm-admin') or \
           (p.identity_provider='oidc' and exists(select 1 from group_role_mapping m where m.role_id=r.id and m.group_name=any(p.oidc_groups)))), '{}'::jsonb) as grants, \
         (p.identity_provider='oidc' and p.oidc_issuer=$2) or \
         (p.identity_provider='local' and $3 and exists(select 1 from local_admin a where a.principal_id=p.id and a.credential_version=p.local_verified_credential_version and (not $4 or a.credential_version::text=$5))) as eligible \
          , (select permissions from api_token t where t.id=$6::uuid and t.principal_id=p.id \
             and t.revoked_at is null and (t.expires_at is null or t.expires_at > now())) as execution_token_permissions \
          from principal p where p.id=$1 and p.authorization_verified_at is not null",
    ).bind(principal_id).bind(context.issuer).bind(context.local_enabled).bind(browser).bind(browser_version)
        .bind(match authority { ExecutionAuthority::Principal => None, ExecutionAuthority::ApiToken { token_id, .. } => Some(*token_id) })
        .fetch_optional(executor).await?;
    let Some(row) = row else { return Ok(None) };
    if !row.get::<Option<bool>, _>("eligible").unwrap_or(false) {
        return Ok(None);
    }
    let grants: serde_json::Value = row.get("grants");
    let matched =
        grants.as_object().expect("SQL constructs an object").keys().cloned().collect::<Vec<_>>();
    let role = if row.get::<bool, _>("oidc_epoch_conflict") {
        None
    } else {
        match select_role(&matched) {
            RoleResolution::Granted(role) => Some(role),
            _ => None,
        }
    };
    let mut permissions = role.as_ref().map_or_else(Vec::new, |role| {
        grants[role]
            .as_array()
            .expect("SQL constructs permission arrays")
            .iter()
            .map(|name| name.as_str().expect("permission names are text").to_owned())
            .collect()
    });
    if let ExecutionAuthority::ApiToken { permission_ceiling, .. } = authority {
        let Some(token_permissions) =
            row.get::<Option<Vec<String>>, _>("execution_token_permissions")
        else {
            return Ok(None);
        };
        permissions.retain(|permission| {
            token_permissions.contains(permission) && permission_ceiling.contains(permission)
        });
    }
    Ok(Some(PrincipalAuthorization {
        principal_id,
        role,
        permissions,
        evidence_revision: row.get("evidence_revision"),
        subject: row.get("subject"),
        display_name: row.get("display_name"),
        execution_authority: authority.clone(),
    }))
}

pub(crate) async fn session_authorization(
    session: &Session,
    state: &crate::AppState,
) -> Result<PrincipalAuthorization, AuthError> {
    let id: String = session
        .get(SESSION_PRINCIPAL_ID)
        .await
        .map_err(|_| AuthError::Session("session read failed".into()))?
        .ok_or(AuthError::Unauthenticated)?;
    let id = id.parse().map_err(|_| AuthError::Unauthenticated)?;
    let version: Option<String> = session
        .get(local::SESSION_LOCAL_CREDENTIAL_VERSION)
        .await
        .map_err(|_| AuthError::Session("session read failed".into()))?;
    resolve_snapshot(
        &state.pool,
        state.auth.authorization_context(),
        id,
        true,
        version.as_deref(),
        &ExecutionAuthority::Principal,
    )
    .await
    .map_err(|_| AuthError::Database("authorization snapshot failed".into()))?
    .ok_or(AuthError::Unauthenticated)
}

pub(super) struct VerifiedOidcEvidence<'a> {
    pub issuer: &'a str,
    pub subject: &'a str,
    pub display_name: &'a str,
    pub groups: Vec<String>,
    pub issued_at: i64,
}

pub(super) async fn record_oidc_evidence(
    pool: &PgPool,
    mut evidence: VerifiedOidcEvidence<'_>,
) -> Result<Uuid, AuthError> {
    evidence.groups.sort();
    evidence.groups.dedup();
    let mut tx = pool.begin().await.map_err(database_error)?;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("oidc:{}", evidence.subject))
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
    let existing = sqlx::query("select id,oidc_issuer,oidc_groups,oidc_issued_at,oidc_epoch_conflict from principal where identity_provider='oidc' and subject=$1 for update")
        .bind(evidence.subject).fetch_optional(&mut *tx).await.map_err(database_error)?;
    let matched: Vec<String> = sqlx::query_scalar("select r.name from group_role_mapping m join role r on r.id=m.role_id where m.group_name=any($1)")
        .bind(&evidence.groups).fetch_all(&mut *tx).await.map_err(database_error)?;
    let (id, conflict) = if let Some(row) = existing {
        let issuer: Option<String> = row.get("oidc_issuer");
        if issuer.as_deref().is_some_and(|issuer| issuer != evidence.issuer) {
            return Err(AuthError::Unauthenticated);
        }
        let old_epoch: Option<i64> = row.get("oidc_issued_at");
        if old_epoch.is_some_and(|epoch| epoch > evidence.issued_at) {
            return Err(AuthError::NoRoleMapped);
        }
        let same_epoch = old_epoch == Some(evidence.issued_at);
        let old_groups: Option<Vec<String>> = row.get("oidc_groups");
        let conflict = same_epoch
            && (row.get::<bool, _>("oidc_epoch_conflict")
                || old_groups.as_ref() != Some(&evidence.groups));
        (row.get::<Uuid, _>("id"), conflict)
    } else {
        super::role_for_login(select_role(&matched))?;
        let id = sqlx::query_scalar("insert into principal(identity_provider,subject,display_name) values('oidc',$1,$2) returning id")
            .bind(evidence.subject).bind(evidence.display_name).fetch_one(&mut *tx).await.map_err(database_error)?;
        (id, false)
    };
    let revision: i64 = sqlx::query_scalar("update principal set oidc_issuer=$2,oidc_groups=$3,oidc_issued_at=$4,oidc_epoch_conflict=$5,authorization_verified_at=now(),display_name=$6,evidence_revision=evidence_revision+case when oidc_issued_at is distinct from $4 or oidc_groups is distinct from $3 or oidc_epoch_conflict is distinct from $5 then 1 else 0 end where id=$1 returning evidence_revision")
        .bind(id).bind(evidence.issuer).bind(&evidence.groups).bind(evidence.issued_at).bind(conflict).bind(evidence.display_name)
        .fetch_one(&mut *tx).await.map_err(database_error)?;
    let role = if conflict {
        Err(AuthError::AmbiguousRoleMapping)
    } else {
        super::role_for_login(select_role(&matched))
    };
    sqlx::query(
        "insert into audit_event(actor_principal_id,action,target) values($1,'auth.evidence',$2)",
    )
    .bind(id)
    .bind(format!(
        "{id}:revision={revision}:group_count={}:outcome={}",
        evidence.groups.len(),
        if role.is_ok() { "granted" } else { "denied" }
    ))
    .execute(&mut *tx)
    .await
    .map_err(database_error)?;
    if role.is_ok() {
        sqlx::query("update principal set last_login_at=now() where id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(database_error)?;
        sqlx::query("insert into audit_event(actor_principal_id,action,target) values($1,'auth.login',$1::text)")
            .bind(id).execute(&mut *tx).await.map_err(database_error)?;
    }
    tx.commit().await.map_err(database_error)?;
    role?;
    Ok(id)
}

fn database_error(_: sqlx::Error) -> AuthError {
    AuthError::Database("principal evidence operation failed".into())
}
