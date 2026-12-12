//! Database-free `OpenAPI` document for the public browser API.
//!
//! `/healthz`, `/readyz`, and `/version` are operational probes, while
//! `/internal/*` has a separate listener and worker token. Neither is part of
//! this browser-facing contract.
//!
//! Handler and wire-struct annotations live in their owning modules.

use utoipa::{
    Modify, OpenApi,
    openapi::{
        OpenApi as Document,
        security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme},
    },
};

use crate::{
    access, audit, auth, form_schema, forms, mcp, notifications, people, preferences,
    principal_directory, reports, resource_batches, resource_operations, resources, rum,
    run_decisions, run_forms, run_payloads, run_tools, runs, secrets, settings, sources,
    template_runs, template_schedules, templates, tokens,
};

#[derive(OpenApi)]
#[openapi(
    info(title = "URM public API", description = "Browser API served below /api"),
    paths(
        auth::login, auth::callback, auth::logout, auth::me,
        auth::local::methods, auth::local::challenge, auth::local::local_login,
        tokens::create_token, tokens::list_tokens, tokens::revoke_token,
        preferences::get_telemetry_consent, preferences::put_telemetry_consent,
        mcp::rpc, mcp::method_not_allowed,
        settings::get_group_role_mappings, settings::put_group_role_mappings,
        settings::list_roles, settings::create_role, settings::update_role, settings::delete_role,
        settings::list_principals,
        settings::retention::get_policy, settings::retention::put_policy,
        settings::retention::preview, settings::retention::history,
        settings::branding::get_branding, settings::branding::get_branding_asset,
        settings::branding::put_branding, settings::branding::reset_branding,
        settings::install_vars::get_install_vars, settings::install_vars::put_install_vars,
        secrets::list_secrets, secrets::create_secret, secrets::delete_secret,
        sources::providers::list_providers,
        sources::list_sources, sources::create_source, sources::get_source, sources::list_source_groups, sources::list_group_sources,
        sources::update_source, sources::delete_source, sources::request_source_sync,
        resources::submit, resources::get_ticket,
        resource_operations::plan, resource_operations::fetch, resource_operations::execute,
        resource_operations::grants, resource_operations::put_grant, resource_operations::delete_grant,
        resource_batches::api::create, resource_batches::api::fetch,
        resource_batches::api::confirm, resource_batches::api::stop, resource_batches::api::retry,
        people::list_people, people::get_person,
        people::create_person_request, people::get_person_request,
        people::list_person_requests, people::approve_person_request, people::reject_person_request,
        people::retire_person,
        audit::list_audit_events, audit::export_audit_events,
        reports::list_dead_accounts,
        reports::list_access_grant_report,
        access::list_access_grants,
        access::notices::list_grant_notices,
        access::inventory::list_access_inventory,
        access::eligibility::check,
        templates::list_actions, templates::list_templates, templates::create_template, templates::get_template,
        templates::update_template, templates::delete_template,
        templates::publish_template, templates::preview_publication, templates::rename_graph_node,
        forms::list_forms, forms::create_form, forms::get_form,
        forms::update_form, forms::delete_form, forms::publish_form,
        template_runs::run_template, template_runs::dry_run_template, template_runs::preflight_template, template_runs::start_run,
        template_runs::get_run_form,
        template_schedules::list_template_schedules, template_schedules::create_template_schedule,
        template_schedules::update_template_schedule, template_schedules::delete_template_schedule,
        runs::list_runs, runs::get_run, runs::get_run_graph, runs::cancel_run, runs::run_events,
        runs::get_run_step_logs,
        run_payloads::delete_run_data,
        run_forms::get_run_form_wait, run_forms::submit_form,
        run_decisions::list_decisions, run_decisions::decide,
        run_tools::list_run_tool_results, run_tools::download_run_tool_output,
        run_tools::delete_run_tool_results,
        run_tools::artifacts::download_run_tool_artifact,
        notifications::list_notifications, notifications::mark_notification_read,
        notifications::list_notification_recipients,
        rum::ingest_rum,
    ),
    components(schemas(
        auth::Profile,
        auth::local::AuthMethods, auth::local::CsrfChallenge, auth::local::LocalLogin,
        tokens::CreateTokenInput, tokens::CreatedApiToken, tokens::ApiTokenSummary,
        preferences::TelemetryConsent, preferences::TelemetryConsentResponse,
        preferences::TelemetryConsentInput,
        settings::GroupRoleMapping, settings::RoleSummary,
        settings::CreateRoleInput, settings::UpdateRolePermissionsInput,
        settings::retention::RetentionPolicy, settings::retention::RetentionPolicyInput,
        settings::retention::RetentionPreview, settings::retention::RetentionApplication,
        settings::retention::RetentionHistory, settings::retention::RetentionStatus,
        settings::branding::Branding, settings::branding::BrandingInput,
        settings::install_vars::InstallConfiguration,
        secrets::SecretSummary, secrets::CreateSecretInput,
        sources::SourceInput, sources::SourceSummary, sources::SourceGroupSummary,
        sources::SourceGroupList, sources::GroupSourceChoice, sources::providers::ProviderSummary,
        sources::SourceSyncRequest,
        resource_batches::model::BatchTicket, resource_batches::model::CreateBatchInput,
        resource_batches::model::BatchRoundAction, resource_batches::model::RetryBatchInput,
        people::PersonSummary, people::PeopleList, people::AccountDetail,
        people::GroupSummary, people::PersonDetail, people::MailboxOnPerson,
        people::CreatePersonRequestInput, people::PersonCreateRequest,
        people::PersonRequest, people::PersonRequestList, people::RequestActor,
        people::PersonRequestDecisionInput,
        people::OffboardingSummary, people::PersonRetirement, people::RetirePersonInput,
        audit::AuditActor, audit::AuditEventSummary, audit::AuditEventList,
        reports::DeadAccountItem, reports::DeadAccountList,
        reports::AccessGrantReportItem, reports::AccessGrantReportList,
        access::GrantedBy, access::AccessGrantItem, access::AccessGrantList,
        access::notices::GrantNoticePolicy, access::notices::GrantNoticeStage,
        access::notices::GrantNoticeTiming, access::notices::GrantNoticeRecipients,
        access::notices::GrantNoticeDeliveryPage, access::notices::GrantNoticeDeliveryItem,
        access::notices::GrantNoticeDeliveryState,
        access::inventory::AccessEntry, access::inventory::AccessInventoryPage, access::inventory::AccessSourceChoice,
        access::eligibility::AccessEligibilityInput, access::eligibility::AccessEligibility,
        access::eligibility::AccessEligibilityReason, access::eligibility::RevokeScope,
        templates::ActionSummary, templates::TemplateSummary, templates::TemplateList, templates::TemplateDetail,
        templates::CreateTemplateInput, templates::PublishTemplateInput,
        templates::PreviewPublicationInput, templates::PreviewPublicationOutput,
        templates::UpdateTemplateInput, templates::RenameGraphNodeInput, templates::RenameGraphNodeOutput,
        templates::GraphViolation, templates::GraphViolations,
        form_schema::FormViolation,
        forms::FormSummary, forms::FormList, forms::FormDetail,
        forms::CreateFormInput, forms::UpdateFormInput,
        forms::PublishFormInput, forms::FormViolations,
        template_runs::TemplateRunInput, template_runs::TemplateRunRequest,
        template_runs::StartRunInput, template_runs::RunForm,
        template_schedules::CreateTemplateScheduleInput,
        template_schedules::UpdateTemplateScheduleInput,
        template_schedules::TemplateSchedule, template_schedules::ScheduleLastRun,
        template_schedules::TemplateScheduleList,
        runs::RunSummary, runs::RunList, runs::RunStepSummary, runs::RunDetail, runs::RunGraph,
        runs::PayloadCleanupUnavailableReason,
        runs::RunStepAttemptSummary, runs::RunStepPhase, runs::RunStepStatus,
        runs::CancelRequestedBy,
        run_forms::FormWait, run_forms::SubmitInput,
        run_decisions::DecisionWaitItem, run_decisions::DecisionWaitList,
        run_decisions::DecisionInput,
        runs::RunStepLogItem, runs::RunStepLogPage,
        run_tools::RunToolResultSummary, run_tools::RunToolResultPage,
        run_tools::DeleteRunToolResultsInput,
        run_payloads::DeleteRunDataInput,
        notifications::NotificationItem, notifications::NotificationList,
        principal_directory::NotificationRecipient,
        principal_directory::NotificationRecipientList,
        rum::RumBatch, rum::RumEvent, rum::RumEventName, rum::RumMetric, rum::RumRating,
    )),
    modifiers(&SessionCookie, &BearerToken, &ResponseDescriptions),
    tags((name = "auth", description = "OIDC session lifecycle"),
         (name = "settings"), (name = "secrets"), (name = "sources"), (name = "people"),
         (name = "audit"), (name = "reports"), (name = "access"), (name = "templates"),
         (name = "forms"), (name = "runs"), (name = "notifications"), (name = "telemetry"))
)]
pub struct ApiDoc;

struct SessionCookie;

struct ResponseDescriptions;

impl Modify for ResponseDescriptions {
    fn modify(&self, document: &mut Document) {
        for path in document.paths.paths.values_mut() {
            for operation in [
                &mut path.get,
                &mut path.put,
                &mut path.post,
                &mut path.delete,
                &mut path.options,
                &mut path.head,
                &mut path.patch,
                &mut path.trace,
            ]
            .into_iter()
            .flatten()
            {
                for (code, response) in &mut operation.responses.responses {
                    if let utoipa::openapi::RefOr::T(response) = response
                        && response.description.is_empty()
                    {
                        response.description = code
                            .parse::<axum::http::StatusCode>()
                            .ok()
                            .and_then(|status| status.canonical_reason())
                            .map_or_else(|| format!("HTTP response {code}"), str::to_owned);
                    }
                }
            }
        }
    }
}

impl Modify for SessionCookie {
    fn modify(&self, document: &mut Document) {
        if let Some(components) = document.components.as_mut() {
            components.add_security_scheme(
                "session",
                SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new("id"))),
            );
        }
    }
}

/// `Authorization: Bearer urm_<64 lowercase hex>` — the non-browser credential
/// issued by `POST /api/tokens` (`migrations/0001_init.sql`).
struct BearerToken;

impl Modify for BearerToken {
    fn modify(&self, document: &mut Document) {
        if let Some(components) = document.components.as_mut() {
            components.add_security_scheme(
                "bearer",
                SecurityScheme::Http(
                    HttpBuilder::new()
                        .scheme(HttpAuthScheme::Bearer)
                        .bearer_format("urm_<64 lowercase hex>")
                        .description(Some(
                            "API token issued by POST /api/tokens; the token narrows the \
                             principal's live RBAC permissions.",
                        ))
                        .build(),
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use utoipa::OpenApi as _;

    use super::ApiDoc;

    #[test]
    fn public_operation_ids_are_unique() {
        let document = serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI serializes");
        let mut owners = std::collections::HashMap::new();
        for (path, item) in document["paths"].as_object().expect("paths") {
            for (method, operation) in item.as_object().expect("path item") {
                if !["get", "post", "put", "patch", "delete", "head", "options", "trace"]
                    .contains(&method.as_str())
                {
                    continue;
                }
                let id = operation["operationId"].as_str().expect("operation ID");
                let previous = owners.insert(id, (method, path));
                assert!(
                    previous.is_none(),
                    "duplicate operation ID {id}: {previous:?} and {method} {path}"
                );
            }
        }
    }

    #[test]
    fn normalized_resource_fields_are_required_on_the_public_wire() {
        use crate::resource_contract::{ResourceObject, ResourceProviderSpec};

        let object: ResourceObject = serde_json::from_value(serde_json::json!({
            "ref": { "source_id": "00000000-0000-4000-8000-000000000001", "resource_type": "user", "external_id": "opaque-id" },
            "freshness": { "origin": "live", "observed_at": "2026-11-04T00:00:00Z" }
        })).expect("provider may omit defaulted fields");
        let provider: ResourceProviderSpec = serde_json::from_value(serde_json::json!({
            "version": 1,
            "types": [{ "name": "user", "title": "User", "identity_attribute": "id",
                "attributes": [{ "name": "id", "title": "ID", "value_type": "string", "mutation_class": "protected" }],
                "operations": [{ "name": "create", "action": "user.create", "permission": "sources.manage",
                    "target": "collection", "effect": "create", "idempotency": "unsafe", "guarantee": "create" }]
            }]
        })).expect("provider metadata defaults");
        let object = serde_json::to_value(object).expect("public resource serialization");
        let provider = serde_json::to_value(provider).expect("public metadata serialization");
        let schemas = serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI serializes");
        for (name, value) in [
            ("ResourceObject", &object),
            ("ResourceFreshness", &object["freshness"]),
            ("ResourceProviderSpec", &provider),
            ("ResourceTypeSpec", &provider["types"][0]),
            ("ResourceReadCapabilities", &provider["types"][0]["read"]),
            ("ResourceAttributeSpec", &provider["types"][0]["attributes"][0]),
            ("ResourceOperationSpec", &provider["types"][0]["operations"][0]),
        ] {
            let required = schemas["components"]["schemas"][name]["required"]
                .as_array()
                .expect("required fields");
            for field in value.as_object().expect("serialized object").keys() {
                assert!(
                    required.iter().any(|item| item.as_str() == Some(field)),
                    "{name}.{field} is always serialized"
                );
            }
        }
    }

    #[test]
    fn responses_have_descriptions() {
        let document = serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI serializes");
        assert_eq!(
            document["paths"]["/api/audit/export"]["get"]["responses"]["200"]["description"],
            "Exported audit events"
        );
        for (path, item) in document["paths"].as_object().expect("paths") {
            for (method, operation) in item.as_object().expect("path item") {
                for (status, response) in operation["responses"].as_object().expect("responses") {
                    assert!(
                        response["description"].as_str().is_some_and(|value| !value.is_empty()),
                        "{method} {path}: {status} has no response description"
                    );
                }
            }
        }
    }

    #[test]
    fn info_uses_crate_release_metadata() {
        let document = ApiDoc::openapi();
        assert_eq!(document.info.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(document.info.license.expect("crate license").name, env!("CARGO_PKG_LICENSE"));
    }

    #[test]
    fn grant_notice_policy_is_the_only_public_notice_contract() {
        let document = serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI serializes");
        let schemas = &document["components"]["schemas"];
        for name in [
            "GrantNoticePolicy",
            "GrantNoticeStage",
            "GrantNoticeTiming",
            "GrantNoticeRecipients",
            "GrantNoticeDeliveryPage",
            "GrantNoticeDeliveryItem",
        ] {
            assert!(schemas[name].is_object(), "{name} is registered");
        }
        for name in ["AccessGrantItem", "AccessGrantReportItem"] {
            let properties = &schemas[name]["properties"];
            assert!(properties["notice_policy"].is_object(), "{name} exposes notice_policy");
            for removed in [
                "notify_person_before_days",
                "notify_manager_before_days",
                "notice_source_id",
                "person_reminder_sent_at",
                "person_expiry_notified_at",
                "manager_reminder_sent_at",
                "manager_expiry_notified_at",
            ] {
                assert!(properties.get(removed).is_none(), "{name} has no obsolete {removed}");
            }
        }
        assert_eq!(schemas["GrantNoticePolicy"]["additionalProperties"], false);
        let route = &document["paths"]["/api/people/{id}/grants/{grant_id}/notices"]["get"];
        assert!(route["security"].is_array());
        assert_eq!(
            route["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/GrantNoticeDeliveryPage"
        );
        let item = &schemas["GrantNoticeDeliveryItem"]["properties"];
        assert_eq!(item["state"]["$ref"], "#/components/schemas/GrantNoticeDeliveryState");
        assert_eq!(
            schemas["GrantNoticeDeliveryState"]["enum"],
            serde_json::json!(["pending", "sending", "sent", "failed", "uncertain", "invalidated"])
        );
        for private in ["claim_token", "source_id", "body", "subject", "last_error", "recorded_at"]
        {
            assert!(item.get(private).is_none(), "public delivery evidence excludes {private}");
        }
    }

    #[test]
    fn mutating_json_operations_document_axum_json_rejections() {
        let document = serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI serializes");
        for (path, method) in [
            ("/api/settings/group-role-mappings", "put"),
            ("/api/secrets", "post"),
            ("/api/sources", "post"),
            ("/api/sources/{name}", "put"),
            ("/api/people", "post"),
            ("/api/people/requests/{id}/approve", "post"),
            ("/api/people/requests/{id}/reject", "post"),
        ] {
            let responses = &document["paths"][path][method]["responses"];
            for status in ["413", "415", "422"] {
                assert!(
                    responses[status]["content"]["text/plain; charset=utf-8"].is_object(),
                    "{method} {path} must document {status} as text/plain"
                );
            }
        }
    }

    /// `login`/`callback` redirect via
    /// `axum::response::Redirect::to`, which is a `303 See Other`
    /// (`axum::response::redirect::Redirect::to`'s own doc comment), not the
    /// `302 Found` an earlier draft of this document declared.
    #[test]
    fn login_and_callback_document_the_actual_redirect_status() {
        let document = ApiDoc::openapi();
        for path in ["/api/auth/login", "/api/auth/callback"] {
            let item = &document.paths.paths[path];
            let operation = item.get.as_ref().expect("both routes are GET");
            assert!(
                operation.responses.responses.contains_key("303"),
                "{path} must document its actual 303 See Other redirect"
            );
            assert!(
                !operation.responses.responses.contains_key("302"),
                "{path} must not document a 302 Found it never sends"
            );
        }
    }

    /// `AccountDetail.capabilities` is `Option<serde_json::Value>` with no
    /// `skip_serializing_if`, so the key is always present on the wire and
    /// only its value is nullable — `#[schema(required = true)]` in
    /// `people::AccountDetail` must keep it out of utoipa's default
    /// "Option means not required" treatment. `serde_json::Value` has no
    /// `OpenAPI` type restriction, which deliberately permits its `null` wire
    /// value as well as the provider-specific JSON it carries.
    #[test]
    fn account_detail_capabilities_is_required_and_nullable() {
        let document = ApiDoc::openapi();
        let schemas = &document.components.expect("components are present").schemas;
        let account_detail = schemas.get("AccountDetail").expect("AccountDetail is registered");
        let utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::Object(object)) =
            account_detail
        else {
            panic!("AccountDetail is expected to be an inline object schema");
        };
        assert!(
            object.required.iter().any(|name| name == "capabilities"),
            "capabilities is always present on the wire and must be required"
        );
        let capabilities = object.properties.get("capabilities").expect("capabilities exists");
        let capabilities =
            serde_json::to_value(capabilities).expect("capabilities schema serializes to JSON");
        assert!(
            capabilities.get("type").is_none(),
            "capabilities is unrestricted JSON and therefore permits null: {capabilities}"
        );
    }

    /// `SourceInput.config` deserializes with `#[serde(default = ...)]`
    /// (`sources::default_config`) — a request that omits it is accepted, so
    /// it must not be in the request schema's `required` list.
    #[test]
    fn source_input_config_is_not_required() {
        let document = ApiDoc::openapi();
        let schemas = &document.components.expect("components are present").schemas;
        let source_input = schemas.get("SourceInput").expect("SourceInput is registered");
        let utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::Object(object)) =
            source_input
        else {
            panic!("SourceInput is expected to be an inline object schema");
        };
        assert!(
            !object.required.iter().any(|name| name == "config"),
            "config has a server-side default and must not be required"
        );
    }
}
