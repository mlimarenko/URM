//! Public selection and history contracts for resource batches.

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    resource_contract::{
        ResourceGuarantee, ResourceOperationRequest, ResourceOperationResult, ResourcePlan,
        ResourceReadError, ResourceTarget,
    },
    resource_operations::{OperationStatus, OwnedOperationView},
};

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateBatchInput {
    pub(crate) idempotency_key: String,
    pub(crate) concurrency: i32,
    pub(crate) items: Vec<BatchSelection>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum BatchSelection {
    Ticket { operation_id: Uuid, target: ResourceTarget, operation: String },
    Request { request: ResourceOperationRequest, observation_id: Option<Uuid> },
}

impl BatchSelection {
    pub(crate) fn identity(&self) -> (&ResourceTarget, &str) {
        match self {
            Self::Ticket { target, operation, .. } => (target, operation),
            Self::Request { request, .. } => (&request.target, &request.operation),
        }
    }
}

impl CreateBatchInput {
    /// Validate selection identity before persisting any part of the batch.
    pub(crate) fn validate(&self, source_id: Uuid) -> Result<(), StatusCode> {
        if !(1..=128).contains(&self.idempotency_key.chars().count())
            || !(1..=10).contains(&self.concurrency)
            || !(1..=128).contains(&self.items.len())
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        for item in &self.items {
            let (target, operation) = item.identity();
            let (source, resource_type, external_id) = match target {
                ResourceTarget::Object { r#ref } => (
                    r#ref.source_id,
                    r#ref.resource_type.as_str(),
                    Some(r#ref.external_id.as_str()),
                ),
                ResourceTarget::Collection { r#ref } => {
                    (r#ref.source_id, r#ref.resource_type.as_str(), None)
                }
            };
            if source != source_id
                || resource_type.is_empty()
                || external_id.is_some_and(str::is_empty)
                || operation.is_empty()
            {
                return Err(StatusCode::BAD_REQUEST);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct BatchRoundAction {
    pub(crate) revision: i64,
    pub(crate) round_id: Uuid,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetryBatchInput {
    pub(crate) revision: i64,
    pub(crate) idempotency_key: String,
    pub(crate) items: Vec<RetryBatchItem>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetryBatchItem {
    pub(crate) item_id: Uuid,
    pub(crate) replacement_operation_id: Option<Uuid>,
    pub(crate) planning: Option<RetryPlanning>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetryPlanning {
    pub(crate) request: ResourceOperationRequest,
    pub(crate) observation_id: Option<Uuid>,
}

impl RetryBatchInput {
    pub(crate) fn validate(&self) -> Result<(), StatusCode> {
        if !(1..=128).contains(&self.idempotency_key.chars().count())
            || !(1..=128).contains(&self.items.len())
            || self.revision < 1
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        let mut ids = std::collections::HashSet::with_capacity(self.items.len());
        if self.items.iter().any(|item| {
            !ids.insert(item.item_id)
                || (item.replacement_operation_id.is_some() && item.planning.is_some())
        }) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct BatchTicket {
    pub(crate) id: Uuid,
    pub(crate) source_id: Uuid,
    pub(crate) revision: i64,
    pub(crate) concurrency: i32,
    pub(crate) items: Vec<BatchItem>,
    pub(crate) rounds: Vec<BatchRound>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct BatchItem {
    pub(crate) id: Uuid,
    pub(crate) ordinal: i32,
    pub(crate) target: ResourceTarget,
    pub(crate) operation: String,
    pub(crate) attempts: Vec<BatchAttempt>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct BatchAttempt {
    pub(crate) id: Uuid,
    pub(crate) ordinal: i32,
    #[schema(required = true)]
    pub(crate) operation_id: Option<Uuid>,
    #[schema(required = true)]
    pub(crate) planning_failure: Option<String>,
    #[schema(required = true)]
    pub(crate) ticket: Option<BatchOperationView>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct BatchOperationView {
    id: Uuid,
    source_id: Uuid,
    source_name: String,
    target: ResourceTarget,
    operation: String,
    status: OperationStatus,
    guarantee: ResourceGuarantee,
    plan: ResourcePlan,
    #[schema(required = true)]
    result: Option<ResourceOperationResult>,
    #[schema(required = true)]
    temporal_run_id: Option<String>,
    #[schema(required = true)]
    error: Option<ResourceReadError>,
}
impl From<OwnedOperationView> for BatchOperationView {
    fn from(view: OwnedOperationView) -> Self {
        Self {
            id: view.id,
            source_id: view.source_id,
            source_name: view.source_name,
            target: view.target,
            operation: view.operation,
            status: view.status,
            guarantee: view.guarantee,
            plan: view.plan,
            result: view.result,
            temporal_run_id: view.temporal_run_id,
            error: view.error,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct BatchRound {
    pub(crate) id: Uuid,
    pub(crate) ordinal: i32,
    pub(crate) state: String,
    pub(crate) members: Vec<BatchRoundMember>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct BatchRoundMember {
    pub(crate) item_id: Uuid,
    pub(crate) attempt_id: Uuid,
    pub(crate) admission: String,
    #[schema(required = true)]
    pub(crate) denial_code: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_contract::{ResourceCollectionRef, ResourceRef};

    fn input(source_id: Uuid) -> CreateBatchInput {
        CreateBatchInput {
            idempotency_key: "key".into(),
            concurrency: 1,
            items: vec![BatchSelection::Ticket {
                operation_id: Uuid::new_v4(),
                target: ResourceTarget::Object {
                    r#ref: ResourceRef {
                        source_id,
                        resource_type: "user".into(),
                        external_id: "one".into(),
                    },
                },
                operation: "update".into(),
            }],
        }
    }

    #[test]
    fn create_rejects_foreign_source_and_invalid_bounds() {
        let source_id = Uuid::new_v4();
        let mut value = input(source_id);
        assert!(value.validate(source_id).is_ok());
        assert_eq!(value.validate(Uuid::new_v4()), Err(StatusCode::BAD_REQUEST));
        value.concurrency = 11;
        assert_eq!(value.validate(source_id), Err(StatusCode::BAD_REQUEST));
        value.concurrency = 1;
        value.items.clear();
        assert_eq!(value.validate(source_id), Err(StatusCode::BAD_REQUEST));
    }

    #[test]
    fn create_rejects_empty_selection_identity() {
        let source_id = Uuid::new_v4();
        let mut value = input(source_id);
        value.items[0] = BatchSelection::Ticket {
            operation_id: Uuid::new_v4(),
            target: ResourceTarget::Collection {
                r#ref: ResourceCollectionRef { source_id, resource_type: String::new() },
            },
            operation: "create".into(),
        };
        assert_eq!(value.validate(source_id), Err(StatusCode::BAD_REQUEST));
    }

    #[test]
    fn retry_rejects_duplicate_items() {
        let item_id = Uuid::new_v4();
        let value = RetryBatchInput {
            revision: 1,
            idempotency_key: "key".into(),
            items: vec![
                RetryBatchItem { item_id, replacement_operation_id: None, planning: None },
                RetryBatchItem { item_id, replacement_operation_id: None, planning: None },
            ],
        };
        assert_eq!(value.validate(), Err(StatusCode::BAD_REQUEST));
    }
}
