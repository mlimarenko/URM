//! Current access authority for inventory launchers; never an execution claim.

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row as _, types::Uuid};
use utoipa::ToSchema;

use crate::{
    AppState,
    directory_identity::MembershipSelection,
    internal::InternalError,
    rbac::{AccessRead, Guard},
};

#[derive(Debug, Deserialize, ToSchema)]
#[serde(tag = "action", deny_unknown_fields)]
pub(crate) enum AccessEligibilityInput {
    #[serde(rename = "access.grant")]
    Grant { person_id: Uuid, account_id: Uuid, group_id: Uuid },
    #[serde(rename = "access.adopt")]
    Adopt { person_id: Uuid, account_id: Uuid, group_id: Uuid },
    #[serde(rename = "access.renew")]
    Renew { person_id: Uuid, grant_id: Uuid },
    #[serde(rename = "access.revoke")]
    Revoke { person_id: Uuid, scope: RevokeScope, grant_id: Option<Uuid> },
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RevokeScope {
    Grant,
    Person,
}

impl AccessEligibilityInput {
    fn person_id(&self) -> Uuid {
        match self {
            Self::Grant { person_id, .. }
            | Self::Adopt { person_id, .. }
            | Self::Renew { person_id, .. }
            | Self::Revoke { person_id, .. } => *person_id,
        }
    }

    fn action(&self) -> &'static str {
        match self {
            Self::Grant { .. } => "access.grant",
            Self::Adopt { .. } => "access.adopt",
            Self::Renew { .. } => "access.renew",
            Self::Revoke { .. } => "access.revoke",
        }
    }

    fn valid(&self) -> bool {
        !self.person_id().is_nil()
            && match self {
                Self::Grant { account_id, group_id, .. }
                | Self::Adopt { account_id, group_id, .. } => {
                    !account_id.is_nil() && !group_id.is_nil()
                }
                Self::Renew { grant_id, .. } => !grant_id.is_nil(),
                Self::Revoke { scope: RevokeScope::Grant, grant_id: Some(id), .. } => !id.is_nil(),
                Self::Revoke { scope: RevokeScope::Person, grant_id: None, .. } => true,
                Self::Revoke { .. } => false,
            }
    }
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AccessEligibilityReason {
    TargetUnavailable,
    AcceptedReceiptMissing,
    ManagedAccessUnavailable,
    NoTargets,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct AccessEligibility {
    eligible: bool,
    #[schema(required = true)]
    reason: Option<AccessEligibilityReason>,
}

impl AccessEligibility {
    const fn denied(reason: AccessEligibilityReason) -> Self {
        Self { eligible: false, reason: Some(reason) }
    }
}

struct Candidate {
    account: Uuid,
    group: Uuid,
    source: Uuid,
    original: Option<Value>,
}

/// Check current actor scope without accepting a command or granting an effect claim.
#[utoipa::path(
    post, path = "/api/access/eligibility", tag = "access", security(("session" = [])),
    request_body = AccessEligibilityInput,
    responses((status = 200, body = AccessEligibility), (status = 400), (status = 401), (status = 403), (status = 500))
)]
pub(crate) async fn check(
    State(state): State<AppState>,
    guard: Guard<AccessRead>,
    body: Result<Json<AccessEligibilityInput>, JsonRejection>,
) -> Result<Json<AccessEligibility>, StatusCode> {
    let Json(input) = body.map_err(|_| StatusCode::BAD_REQUEST)?;
    if !input.valid() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut tx = state.pool.begin().await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let result = evaluate(&mut tx, &state, guard.principal_id, &input).await;
    tx.rollback().await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    match result {
        Ok(value) => Ok(Json(value)),
        Err(
            InternalError::Conflict(_)
            | InternalError::Unprocessable(_)
            | InternalError::AccessAdmissionRefused,
        ) => Ok(Json(AccessEligibility::denied(AccessEligibilityReason::ManagedAccessUnavailable))),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

async fn evaluate(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    state: &AppState,
    principal: Uuid,
    input: &AccessEligibilityInput,
) -> Result<AccessEligibility, InternalError> {
    let person = input.person_id();
    let retired: Option<bool> =
        sqlx::query_scalar("select retired_at is not null from person where id=$1")
            .bind(person)
            .fetch_optional(&mut **tx)
            .await?;
    if retired.is_none() || (retired == Some(true) && input.action() != "access.revoke") {
        return Ok(AccessEligibility::denied(AccessEligibilityReason::TargetUnavailable));
    }
    let candidates = match input {
        AccessEligibilityInput::Grant { account_id, group_id, .. }
        | AccessEligibilityInput::Adopt { account_id, group_id, .. } => {
            let source: Option<Uuid> =
                sqlx::query_scalar("select source_id from account where id=$1 and person_id=$2")
                    .bind(account_id)
                    .bind(person)
                    .fetch_optional(&mut **tx)
                    .await?;
            let Some(source) = source else {
                return Ok(AccessEligibility::denied(AccessEligibilityReason::TargetUnavailable));
            };
            vec![Candidate { account: *account_id, group: *group_id, source, original: None }]
        }
        _ => {
            let grant = match input {
                AccessEligibilityInput::Renew { grant_id, .. } => Some(*grant_id),
                AccessEligibilityInput::Revoke { grant_id, .. } => *grant_id,
                _ => unreachable!(),
            };
            let rows = sqlx::query(
                "select g.account_id, g.group_id, a.source_id, g.provider_receipt \
                 from access_grant g join account a on a.id=g.account_id \
                 where g.person_id=$1 and ($2::uuid is null or g.id=$2) \
                 and ($2::uuid is not null or g.revoked_at is null) order by a.source_id,g.id",
            )
            .bind(person)
            .bind(grant)
            .fetch_all(&mut **tx)
            .await?;
            if rows.is_empty() {
                return Ok(AccessEligibility::denied(AccessEligibilityReason::NoTargets));
            }
            let mut candidates = Vec::with_capacity(rows.len());
            for row in rows {
                let original: Option<Value> = row.get("provider_receipt");
                if original.is_none() {
                    return Ok(AccessEligibility::denied(
                        AccessEligibilityReason::AcceptedReceiptMissing,
                    ));
                }
                candidates.push(Candidate {
                    account: row.get("account_id"),
                    group: row.get("group_id"),
                    source: row.get("source_id"),
                    original,
                });
            }
            candidates
        }
    };
    for candidate in candidates {
        super::process::authorize_membership(
            tx,
            &state.auth,
            principal,
            input.action(),
            MembershipSelection {
                person,
                account: candidate.account,
                group: candidate.group,
                source: candidate.source,
            },
            candidate.original.as_ref(),
        )
        .await?;
    }
    Ok(AccessEligibility { eligible: true, reason: None })
}

#[cfg(test)]
mod tests {
    use super::AccessEligibilityInput;
    use serde_json::json;
    use sqlx::types::Uuid;

    #[test]
    fn selectors_are_strict_and_do_not_accept_execution_authority() {
        let person = Uuid::new_v4();
        let account = Uuid::new_v4();
        let group = Uuid::new_v4();
        let input = json!({"action":"access.grant","person_id":person,"account_id":account,"group_id":group});
        assert!(serde_json::from_value::<AccessEligibilityInput>(input.clone()).unwrap().valid());
        for field in ["actor_id", "provider_receipt", "source_id", "grant_id"] {
            let mut extra = input.clone();
            extra[field] = json!(Uuid::new_v4());
            assert!(serde_json::from_value::<AccessEligibilityInput>(extra).is_err(), "{field}");
        }
        let mut nil = input;
        nil["account_id"] = json!(Uuid::nil());
        assert!(!serde_json::from_value::<AccessEligibilityInput>(nil).unwrap().valid());
    }

    #[test]
    fn revoke_scope_cannot_silently_expand_a_grant_to_a_person() {
        let person = Uuid::new_v4();
        let grant = Uuid::new_v4();
        for (scope, grant_id, valid) in [
            ("grant", Some(grant), true),
            ("grant", None, false),
            ("person", Some(grant), false),
            ("person", None, true),
        ] {
            let input = json!({"action":"access.revoke","person_id":person,"scope":scope,"grant_id":grant_id});
            assert_eq!(
                serde_json::from_value::<AccessEligibilityInput>(input).unwrap().valid(),
                valid
            );
        }
    }
}
