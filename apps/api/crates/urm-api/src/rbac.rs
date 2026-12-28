//! Permission extractors over the canonical principal authorization snapshot.

use std::marker::PhantomData;

use axum::{
    extract::FromRequestParts,
    http::{StatusCode, request::Parts},
    response::IntoResponse,
};
use tower_sessions::Session;
use tracing::warn;

use crate::{
    AppState,
    auth::{self, principal::PrincipalAuthorization},
};

/// A permission name from `migrations/0001_init.sql`'s `permission`
/// catalog. [`Guard`]'s type parameter names the permission a handler
/// requires at the type level, so it reads at the call site instead of
/// hiding in a string argument.
pub(crate) trait Permission {
    const NAME: &'static str;
}

/// Settings administration: `GET`/`PUT /api/settings/group-role-mappings`.
pub(crate) struct SettingsManage;

impl Permission for SettingsManage {
    const NAME: &'static str = "settings.manage";
}

/// Source administration: `GET/POST/PUT/DELETE /api/sources`.
pub(crate) struct SourcesManage;

impl Permission for SourcesManage {
    const NAME: &'static str = "sources.manage";
}

/// Secret administration: `GET/POST/DELETE /api/secrets`.
pub(crate) struct SecretsManage;

impl Permission for SecretsManage {
    const NAME: &'static str = "secrets.manage";
}

/// People directory reads: `GET /api/people`, `GET /api/people/{id}`.
pub(crate) struct PeopleRead;

impl Permission for PeopleRead {
    const NAME: &'static str = "people.read";
}

/// Scheduling the creation of a directory account: `POST /api/people` and its
/// `GET /api/people/requests/{id}` follow-up. Separate from [`PeopleRead`]:
/// reading the directory and asking for a write into a source's directory are
/// different authorities (`migrations/0001_init.sql`).
pub(crate) struct PeopleCreate;

impl Permission for PeopleCreate {
    const NAME: &'static str = "people.create";
}

/// Deciding a person-create request that a source requires approval for:
/// `POST /api/people/requests/{id}/approve` and `/reject`, and — together with
/// [`PeopleCreate`] — reading the request list and card
/// (`migrations/0001_init.sql`). Separate from [`PeopleCreate`]:
/// asking for a directory write and allowing someone else's request into the
/// directory are different authorities.
pub(crate) struct PeopleApprove;

impl Permission for PeopleApprove {
    const NAME: &'static str = "people.approve";
}

/// Managing a person's lifecycle: `POST /api/people/{id}/retire` and the
/// offboarding request it queues. Separate from [`PeopleRead`]: reading the
/// directory and ending a person's access are different authorities.
pub(crate) struct PeopleManage;

impl Permission for PeopleManage {
    const NAME: &'static str = "people.manage";
}

/// Mailbox directory reads: `GET /api/mailboxes`, `GET /api/mailboxes/{id}`.
pub(crate) struct MailRead;

impl Permission for MailRead {
    const NAME: &'static str = "mail.read";
}

/// Audit trail reads: `GET /api/audit/events`.
pub(crate) struct AuditRead;

impl Permission for AuditRead {
    const NAME: &'static str = "audit.read";
}

/// Access-grant reads: `GET /api/people/{id}/grants`.
pub(crate) struct AccessRead;

impl Permission for AccessRead {
    const NAME: &'static str = "access.read";
}

/// Process access administration, combined with current `runs.start` at
/// publication, launch, schedule enqueue and proved internal command boundaries.
pub(crate) struct AccessManage;

impl Permission for AccessManage {
    const NAME: &'static str = "access.manage";
}

/// Template administration and publishing: `GET/POST /api/templates` and every
/// version/publish route below it.
pub(crate) struct TemplatesPublish;

impl Permission for TemplatesPublish {
    const NAME: &'static str = "templates.publish";
}

/// Workflow run history reads: `GET /api/runs`.
pub(crate) struct RunsRead;

impl Permission for RunsRead {
    const NAME: &'static str = "runs.read";
}

/// Asking a running workflow execution to stop: `POST /api/runs/{id}/cancel`.
/// Separate from [`RunsRead`] — stopping a live execution is a mutation, not a
/// read, and only operators and admins carry it (`migrations/0001_init.sql`).
pub(crate) struct RunsCancel;

impl Permission for RunsCancel {
    const NAME: &'static str = "runs.cancel";
}

/// Deleting the captured tool output of one step attempt:
/// `DELETE /api/runs/{id}/steps/{step_id}/tools`. Separate from [`RunsRead`]:
/// reading run history and erasing captured process output are different
/// authorities, and only admins carry it by default
/// (`migrations/0001_init.sql`).
pub(crate) struct RunsToolsCleanup;

pub(crate) struct RunsDataCleanup;
impl Permission for RunsDataCleanup {
    const NAME: &'static str = "runs.data.cleanup";
}

/// Deciding a durable approval or paused-action wait:
/// `POST /api/runs/{id}/decisions/{wait_id}`. Separate from [`RunsRead`]:
/// reading a wait does not authorize deciding it, and an approval additionally
/// requires the caller's current assignment (`migrations/0001_init.sql`).
pub(crate) struct RunsDecide;

impl Permission for RunsDecide {
    const NAME: &'static str = "runs.decide";
}

impl Permission for RunsToolsCleanup {
    const NAME: &'static str = "runs.tools.cleanup";
}

/// Starting a template run: `POST /api/templates/{name}/run` and
/// `POST /api/templates/{name}/dry-run`. The role catalogue reserves this
/// permission parametrized per template (`runs.start:<template>`); the static
/// name covers both routes until a per-template grant exists
/// (`migrations/0001_init.sql`).
pub(crate) struct RunsStart;

impl Permission for RunsStart {
    const NAME: &'static str = "runs.start";
}

/// Template schedule administration: `GET/POST /api/templates/{name}/schedules`
/// and the `PATCH`/`DELETE` below them (`migrations/0001_init.sql`).
/// Separate from [`TemplatesPublish`]: publishing a template and deciding that
/// it runs on a cadence are different authorities.
pub(crate) struct SchedulesManage;

impl Permission for SchedulesManage {
    const NAME: &'static str = "schedules.manage";
}

/// Reading and marking read one's own portal notifications:
/// `GET /api/notifications` and `POST /api/notifications/{id}/read`
/// (`migrations/0001_init.sql`). The permission opens the
/// route; the handler still scopes every row to the guard's own principal, so
/// holding it never exposes another principal's inbox.
pub(crate) struct NotificationsRead;

impl Permission for NotificationsRead {
    const NAME: &'static str = "notifications.read";
}

/// Permission guard retaining the same snapshot for secondary checks.
pub(crate) struct Guard<P: Permission> {
    pub(crate) principal_id: sqlx::types::Uuid,
    authorization: PrincipalAuthorization,
    _permission: PhantomData<P>,
}

impl<P: Permission> Guard<P> {
    pub(crate) fn authorize(authorization: PrincipalAuthorization) -> Result<Self, GuardError> {
        if !authorization.holds(P::NAME) {
            return Err(GuardError::Forbidden);
        }
        Ok(Self {
            principal_id: authorization.principal_id,
            authorization,
            _permission: PhantomData,
        })
    }

    pub(crate) fn authorization(&self) -> &PrincipalAuthorization {
        &self.authorization
    }

    pub(crate) fn holds<P2: Permission>(&self) -> bool {
        self.authorization.holds(P2::NAME)
    }

    /// Checks a permission name against the same request snapshot; for names
    /// the caller learns at runtime (requested API-token scopes) rather than
    /// from a [`Permission`] type parameter.
    pub(crate) fn holds_name(&self, permission: &str) -> bool {
        self.authorization.holds(permission)
    }
}

async fn session_identity(
    parts: &mut Parts,
    state: &AppState,
) -> Result<PrincipalAuthorization, GuardError> {
    let session = Session::from_request_parts(parts, state)
        .await
        .map_err(|_| GuardError::Session("session unavailable".into()))?;
    auth::principal::session_authorization(&session, state).await.map_err(|error| match error {
        auth::AuthError::Unauthenticated => GuardError::Unauthenticated,
        auth::AuthError::Session(detail) => GuardError::Session(detail),
        _ => GuardError::Database("authorization unavailable".into()),
    })
}

impl<P: Permission> FromRequestParts<AppState> for Guard<P> {
    type Rejection = GuardError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Self::authorize(session_identity(parts, state).await?)
    }
}

/// Any-of permission guard over one snapshot, never separate role queries.
pub(crate) struct AnyOf<P1: Permission, P2: Permission> {
    pub(crate) principal_id: sqlx::types::Uuid,
    authorization: PrincipalAuthorization,
    _permissions: PhantomData<(P1, P2)>,
}
impl<P1: Permission, P2: Permission> AnyOf<P1, P2> {
    pub(crate) fn authorize(authorization: PrincipalAuthorization) -> Result<Self, GuardError> {
        if !authorization.holds(P1::NAME) && !authorization.holds(P2::NAME) {
            return Err(GuardError::Forbidden);
        }
        Ok(Self {
            principal_id: authorization.principal_id,
            authorization,
            _permissions: PhantomData,
        })
    }

    pub(crate) fn holds<P3: Permission>(&self) -> bool {
        self.authorization.holds(P3::NAME)
    }
}
impl<P1: Permission, P2: Permission> FromRequestParts<AppState> for AnyOf<P1, P2> {
    type Rejection = GuardError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Self::authorize(session_identity(parts, state).await?)
    }
}

#[derive(Debug)]
pub(crate) enum GuardError {
    Unauthenticated,
    Forbidden,
    Database(String),
    Session(String),
}

impl GuardError {
    /// The client-facing status and message plus, for the failures worth
    /// logging, the log scope and its detail. One `warn!` in
    /// [`IntoResponse::into_response`] then covers every variant: each logging
    /// macro expands to enough `if` expressions to trip
    /// `clippy::cognitive_complexity` on its own once a match shares the
    /// function.
    fn classify(self) -> (StatusCode, String, Option<(&'static str, String)>) {
        match self {
            Self::Unauthenticated => {
                (StatusCode::UNAUTHORIZED, "not authenticated".to_owned(), None)
            }
            Self::Forbidden => (StatusCode::FORBIDDEN, "insufficient permission".to_owned(), None),
            Self::Database(detail) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error".to_owned(),
                Some(("guard database operation failed", detail)),
            ),
            Self::Session(detail) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error".to_owned(),
                Some(("guard session operation failed", detail)),
            ),
        }
    }
}

impl IntoResponse for GuardError {
    fn into_response(self) -> axum::response::Response {
        let (status, message, failure) = self.classify();
        if let Some((scope, detail)) = failure {
            warn!(%detail, "{}", scope);
        }
        (status, message).into_response()
    }
}
