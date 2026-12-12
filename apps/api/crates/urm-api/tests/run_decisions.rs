//! Real-Postgres decision-wait boundary: open/retry, assignment, revision CAS,
//! idempotent replay and terminal fencing (`URM-233`).
use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::{PgPool, Row as _, types::Uuid};

mod common;
const TOKEN: &str = "decision-wait-contract-synthetic-worker-token";

#[tokio::test]
async fn opening_the_same_wait_twice_keeps_the_first_deadline() {
    let f = Fixture::new().await;
    let (status, first) = f
        .open(json!({"node_id":"approve","occurrence":1,"kind":"approval",
            "assignees":"role:urm-admin","timeout_seconds":600}))
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["status"], "waiting");
    assert_eq!(first["revision"], 1);
    assert_eq!(first["action"], Value::Null);
    assert!(first["opened_at"].is_string());
    assert!(first["deadline_at"].is_string());

    let (status, retry) = f
        .open(json!({"node_id":"approve","occurrence":1,"kind":"approval",
            "assignees":"role:urm-operator","timeout_seconds":5}))
        .await;
    assert_eq!(status, StatusCode::OK, "{retry}");
    assert_eq!(retry["wait_id"], first["wait_id"]);
    assert_eq!(retry["deadline_at"], first["deadline_at"], "a retry never restarts the deadline");
    let assignees: Value =
        sqlx::query_scalar("select assignees from run_decision_wait where id=$1")
            .bind(wait_id(&first))
            .fetch_one(&f.pool)
            .await
            .expect("stored assignment");
    assert_eq!(assignees, json!([{"kind":"role","name":"urm-admin"}]));
    assert!(
        sqlx::query("update run_decision_wait set node_id='elsewhere' where id=$1")
            .bind(wait_id(&first))
            .execute(&f.pool)
            .await
            .is_err(),
        "the fence keeps the identity that names this wait immutable"
    );

    let (status, no_timeout) = f
        .open(json!({"node_id":"approve","occurrence":2,"kind":"approval",
            "assignees":"role:urm-admin","timeout_seconds":null}))
        .await;
    assert_eq!(status, StatusCode::OK, "{no_timeout}");
    assert_eq!(no_timeout["deadline_at"], Value::Null);
}

#[tokio::test]
async fn a_fractional_timeout_opens_without_rounding() {
    let f = Fixture::new().await;
    let (status, wait) = f
        .open(json!({"node_id":"approve","occurrence":1,"kind":"approval",
            "assignees":"role:urm-admin","timeout_seconds":0.5}))
        .await;
    assert_eq!(status, StatusCode::OK, "{wait}");
    let parse = |value: &Value| {
        time::OffsetDateTime::parse(
            value.as_str().expect("RFC 3339 timestamp"),
            &time::format_description::well_known::Rfc3339,
        )
        .expect("RFC 3339 timestamp")
    };
    let opened = parse(&wait["opened_at"]);
    let deadline = parse(&wait["deadline_at"]);
    assert_eq!(
        (deadline - opened).whole_milliseconds(),
        500,
        "a 0.5s author timeout stays half a second"
    );

    for timeout in [-1.0, 315_360_000.0] {
        let (status, body) = f
            .open(json!({"node_id":"approve","occurrence":2,"kind":"approval",
                "assignees":"role:urm-admin","timeout_seconds":timeout}))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{timeout}: {body}");
    }
}

#[tokio::test]
async fn a_decision_node_must_be_the_pinned_kind() {
    let f = Fixture::new().await;
    for body in [
        json!({"node_id":"approve","occurrence":1,"kind":"pause","assignees":"","timeout_seconds":null}),
        json!({"node_id":"dangerous","occurrence":1,"kind":"approval","assignees":"role:urm-admin","timeout_seconds":null}),
        json!({"node_id":"plain","occurrence":1,"kind":"pause","assignees":"","timeout_seconds":null}),
        json!({"node_id":"missing","occurrence":1,"kind":"approval","assignees":"role:urm-admin","timeout_seconds":null}),
    ] {
        let (status, body) = f.open(body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
    }
    let (status, _) = f
        .open(json!({"node_id":"dangerous","occurrence":1,"kind":"pause","assignees":"","timeout_seconds":null}))
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn invisible_and_ambiguous_assignees_are_rejected_before_the_wait_exists() {
    let f = Fixture::new().await;
    let unknown_role = format!("unknown-role-{}", common::unique_suffix());
    for assignees in [
        String::new(),
        "   ".to_owned(),
        "urm-admin".to_owned(),
        "role:".to_owned(),
        format!("role:{unknown_role}"),
        format!("principal:nobody-{}", common::unique_suffix()),
        "role:urm-admin,principal:".to_owned(),
    ] {
        let (status, body) = f
            .open(json!({"node_id":"approve","occurrence":1,"kind":"approval",
                "assignees":assignees,"timeout_seconds":null}))
            .await;
        assert!(
            matches!(status, StatusCode::BAD_REQUEST | StatusCode::CONFLICT),
            "{assignees}: {status} {body}"
        );
    }
    let (status, _) = f
        .open(json!({"node_id":"dangerous","occurrence":1,"kind":"pause",
            "assignees":"role:urm-admin","timeout_seconds":null}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a pause wait takes no assignees");
    let waits: i64 = sqlx::query_scalar("select count(*) from run_decision_wait where run_id=$1")
        .bind(f.run)
        .fetch_one(&f.pool)
        .await
        .expect("wait count");
    assert_eq!(waits, 0);
}

#[tokio::test]
async fn assignment_must_name_the_current_caller() {
    let f = Fixture::new().await;
    let (_, assigned_to_auditor) = f
        .open(json!({"node_id":"approve","occurrence":1,"kind":"approval",
            "assignees":"role:urm-readonly","timeout_seconds":null}))
        .await;
    let auditor = common::authenticated_cookie(&f.public, &f.pool, "urm-readonly").await;
    let (status, _) =
        f.decide_as(&auditor, &assigned_to_auditor, Uuid::new_v4(), 1, "approve").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "auditor lacks runs.decide");
    let (status, _) = f.decide(&assigned_to_auditor, Uuid::new_v4(), 1, "approve").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "admin holds runs.decide but is not assigned");

    let (_, assigned_to_principal) = f
        .open(json!({"node_id":"approve","occurrence":2,"kind":"approval",
            "assignees":format!("principal:{}", f.subject),"timeout_seconds":null}))
        .await;
    let (status, decided) = f.decide(&assigned_to_principal, Uuid::new_v4(), 1, "approve").await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["status"], "decided");
    assert_eq!(decided["action"], "approve");
}

#[tokio::test]
async fn a_decision_is_idempotent_and_revision_fenced() {
    let f = Fixture::new().await;
    let (_, wait) = f
        .open(json!({"node_id":"approve","occurrence":1,"kind":"approval",
            "assignees":"role:urm-admin","timeout_seconds":3600}))
        .await;
    let (status, listed) = f.list().await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(listed["items"][0]["allowed_actions"], json!(["approve", "reject"]));
    assert_eq!(listed["items"][0]["wait_id"], wait["wait_id"]);

    let decision = Uuid::new_v4();
    let (status, decided) = f.decide(&wait, decision, 1, "approve").await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["status"], "decided");
    assert_eq!(decided["revision"], 2);
    assert_eq!(decided["action"], "approve");
    assert_eq!(decided["allowed_actions"], json!([]), "a decided wait offers nothing else");
    let audit: i64 = sqlx::query_scalar(
        "select count(*) from audit_event where action='run.decision' and run_id=$1",
    )
    .bind(f.run)
    .fetch_one(&f.pool)
    .await
    .expect("audit count");
    assert_eq!(audit, 1);

    let (status, replay) = f.decide(&wait, decision, 1, "approve").await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["status"], "decided");
    assert_eq!(replay["action"], "approve");
    assert_eq!(f.decision_rows(&wait).await, 1, "the retry records no second decision");
    let audit: i64 = sqlx::query_scalar(
        "select count(*) from audit_event where action='run.decision' and run_id=$1",
    )
    .bind(f.run)
    .fetch_one(&f.pool)
    .await
    .expect("audit count");
    assert_eq!(audit, 1, "the retry writes no second audit event");

    for (token, revision, action) in [
        (decision, 1, "reject"),
        (decision, 2, "approve"),
        (Uuid::new_v4(), 1, "approve"),
        (Uuid::new_v4(), 2, "approve"),
    ] {
        let (status, body) = f.decide(&wait, token, revision, action).await;
        assert_eq!(status, StatusCode::CONFLICT, "{token} {revision} {action}: {body}");
    }

    let (status, consumed) = f.worker_complete(&wait, 2, "consumed").await;
    assert_eq!(status, StatusCode::OK, "{consumed}");
    assert_eq!(consumed["status"], "completed");
    assert_eq!(consumed["revision"], 3);
    assert_eq!(consumed["action"], "approve");
    let (status, replay) = f.worker_complete(&wait, 2, "consumed").await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["status"], "completed");
    let (status, _) = f.worker_complete(&wait, 1, "consumed").await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, replay) = f.worker_complete(&wait, 3, "consumed").await;
    assert_eq!(status, StatusCode::OK, "the current revision is also an exact replay");
    assert_eq!(replay["status"], "completed");
    let (status, _) = f.worker_complete(&wait, 3, "canceled").await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn one_decision_identity_cannot_decide_another_wait() {
    let f = Fixture::new().await;
    let (_, first) = f
        .open(json!({"node_id":"approve","occurrence":1,"kind":"approval",
            "assignees":"role:urm-admin","timeout_seconds":null}))
        .await;
    let (_, second) = f
        .open(json!({"node_id":"approve","occurrence":2,"kind":"approval",
            "assignees":"role:urm-admin","timeout_seconds":null}))
        .await;
    let decision = Uuid::new_v4();
    assert_eq!(f.decide(&first, decision, 1, "approve").await.0, StatusCode::OK);
    let (status, body) = f.decide(&second, decision, 1, "reject").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(f.decision_rows(&second).await, 0);
    let (status, _) = f.decide(&second, Uuid::new_v4(), 1, "reject").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_canceled_run_fences_new_decisions_but_keeps_a_recorded_one() {
    let f = Fixture::new().await;
    let (_, undecided) = f
        .open(json!({"node_id":"approve","occurrence":1,"kind":"approval",
            "assignees":"role:urm-admin","timeout_seconds":3600}))
        .await;
    let (_, decided) = f
        .open(json!({"node_id":"approve","occurrence":2,"kind":"approval",
            "assignees":"role:urm-admin","timeout_seconds":3600}))
        .await;
    assert_eq!(f.decide(&decided, Uuid::new_v4(), 1, "approve").await.0, StatusCode::OK);
    sqlx::query("update run set status='canceled',finished_at=now() where id=$1")
        .bind(f.run)
        .execute(&f.pool)
        .await
        .expect("terminal run");

    let (status, fenced) = f.worker_get(&undecided).await;
    assert_eq!(status, StatusCode::OK, "{fenced}");
    assert_eq!(fenced["status"], "canceled");
    assert_eq!(fenced["action"], Value::Null);
    assert_eq!(fenced["revision"], 2);
    let (status, _) = f.decide(&undecided, Uuid::new_v4(), 2, "approve").await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, replay) = f.worker_complete(&undecided, 1, "canceled").await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["status"], "canceled");

    let (status, kept) = f.worker_get(&decided).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["status"], "canceled");
    assert_eq!(kept["action"], "approve", "the recorded decision survives the fence");
}

#[tokio::test]
async fn an_expired_deadline_fences_an_undecided_wait_only() {
    let f = Fixture::with_historical_run().await;
    let expired = f.historical_wait(1, false).await;
    let decided = f.historical_wait(2, true).await;

    let (status, fenced) = f.worker_get(&expired).await;
    assert_eq!(status, StatusCode::OK, "{fenced}");
    assert_eq!(fenced["status"], "expired");
    let (status, _) = f.decide(&expired, Uuid::new_v4(), 1, "approve").await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, replay) = f.worker_complete(&expired, 1, "expired").await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["status"], "expired");

    let (status, kept) = f.worker_get(&decided).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["status"], "decided", "an accepted decision outlives its deadline");
    assert_eq!(f.worker_complete(&decided, 2, "consumed").await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_paused_action_offers_resume_and_skip_without_an_assignment() {
    let f = Fixture::new().await;
    let (status, wait) = f
        .open(json!({"node_id":"dangerous","occurrence":1,"kind":"pause",
            "assignees":"","timeout_seconds":null}))
        .await;
    assert_eq!(status, StatusCode::OK, "{wait}");
    let (status, listed) = f.list().await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["items"][0]["kind"], "pause");
    assert_eq!(listed["items"][0]["allowed_actions"], json!(["resume", "skip"]));
    let (status, decided) = f.decide(&wait, Uuid::new_v4(), 1, "skip").await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["action"], "skip");
    assert_eq!(f.worker_complete(&wait, 2, "consumed").await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_wait_is_only_addressed_through_its_own_run() {
    let f = Fixture::new().await;
    let (_, wait) = f
        .open(json!({"node_id":"approve","occurrence":1,"kind":"approval",
            "assignees":"role:urm-admin","timeout_seconds":null}))
        .await;
    let other = f.other_run().await;
    let (status, _) = common::request(
        &f.public,
        "POST",
        &format!("/api/runs/{other}/decisions/{}", wait["wait_id"].as_str().expect("id")),
        Some(&f.cookie),
        Some(json!({"decision_id":Uuid::new_v4(),"expected_revision":1,"action":"approve"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = common::request(
        &f.public,
        "POST",
        &format!("/api/runs/{}/decisions/{}", f.run, Uuid::new_v4()),
        Some(&f.cookie),
        Some(json!({"decision_id":Uuid::new_v4(),"expected_revision":1,"action":"approve"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

fn wait_id(wait: &Value) -> Uuid {
    wait["wait_id"].as_str().expect("wait UUID").parse().expect("UUID")
}

struct Fixture {
    pool: PgPool,
    public: axum::Router,
    internal: axum::Router,
    cookie: String,
    subject: String,
    run: Uuid,
    temporal: String,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_run_age(false).await
    }

    async fn with_historical_run() -> Self {
        Self::with_run_age(true).await
    }

    async fn with_run_age(historical: bool) -> Self {
        let (public, pool) = common::router_and_pool().await;
        let (cookie, owner) =
            common::authenticated_cookie_and_principal(&public, &pool, "urm-admin").await;
        let subject: String = sqlx::query_scalar("select subject from principal where id=$1")
            .bind(owner)
            .fetch_one(&pool)
            .await
            .expect("owner subject");
        let temporal = format!("decision-{}", common::unique_suffix());
        let body = json!({"nodes":[
            {"id":"approve","type":"approval","assignees":"{{ vars.approver }}"},
            {"id":"dangerous","type":"action","action":"directory.create_user","on_fail":"pause"},
            {"id":"plain","type":"action","action":"directory.create_user"}
        ]});
        let manifest = common::empty_execution_manifest();
        let name = format!("decision-test-{}", common::unique_suffix());
        let template: Uuid = sqlx::query_scalar(
            "insert into template(name,body,revision,published,execution_manifest) values($1,$2,1,true,$3) returning id",
        )
        .bind(&name).bind(&body).bind(&manifest).fetch_one(&pool).await.expect("template fixture");
        let request: Uuid = sqlx::query_scalar(
            "insert into template_run_request \
             (template_id,template_name,template_revision,requested_by_principal_id,body,execution_manifest,status,temporal_run_id,created_at,updated_at) \
             values ($1,$2,1,$3,$4,$5,'started',$6, \
                     now()-case when $7 then interval '3 hours' else interval '0' end, \
                     now()-case when $7 then interval '3 hours' else interval '0' end) returning id",
        )
        .bind(template).bind(&name).bind(owner).bind(&body).bind(&manifest).bind(&temporal).bind(historical)
            .fetch_one(&pool).await.expect("request fixture");
        let run: Uuid = sqlx::query_scalar(
            "insert into run (temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision) \
             values ($1,$2,'urm.run-template','running',now()-case when $5 then interval '3 hours' else interval '0' end,$3,$4,1) returning id",
        )
        .bind(format!("template-run-{request}")).bind(&temporal).bind(request).bind(&name).bind(historical)
            .fetch_one(&pool).await.expect("run fixture");
        let internal = common::internal_router(pool.clone(), TOKEN);
        Self { pool, public, internal, cookie, subject, run, temporal }
    }

    fn open_path(&self) -> String {
        format!("/internal/runs/{}/decisions/open", self.temporal)
    }

    fn wait_path(wait: &Value) -> String {
        format!("/internal/run-decisions/{}", wait["wait_id"].as_str().expect("wait UUID"))
    }

    async fn open(&self, body: Value) -> (StatusCode, Value) {
        self.worker("POST", &self.open_path(), body).await
    }

    async fn worker_get(&self, wait: &Value) -> (StatusCode, Value) {
        self.worker("GET", &Self::wait_path(wait), Value::Null).await
    }

    async fn worker_complete(
        &self,
        wait: &Value,
        revision: i64,
        outcome: &str,
    ) -> (StatusCode, Value) {
        self.worker(
            "POST",
            &format!("{}/complete", Self::wait_path(wait)),
            json!({"revision":revision,"outcome":outcome}),
        )
        .await
    }

    async fn worker(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        common::request_with_bearer_and_body(&self.internal, method, path, Some(TOKEN), body).await
    }

    async fn list(&self) -> (StatusCode, Value) {
        common::request(
            &self.public,
            "GET",
            &format!("/api/runs/{}/decisions", self.run),
            Some(&self.cookie),
            None,
        )
        .await
    }

    async fn decide(
        &self,
        wait: &Value,
        decision: Uuid,
        revision: i64,
        action: &str,
    ) -> (StatusCode, Value) {
        self.decide_as(&self.cookie, wait, decision, revision, action).await
    }

    async fn decide_as(
        &self,
        cookie: &str,
        wait: &Value,
        decision: Uuid,
        revision: i64,
        action: &str,
    ) -> (StatusCode, Value) {
        common::request(
            &self.public,
            "POST",
            &format!("/api/runs/{}/decisions/{}", self.run, wait["wait_id"].as_str().expect("id")),
            Some(cookie),
            Some(json!({"decision_id":decision,"expected_revision":revision,"action":action})),
        )
        .await
    }

    async fn decision_rows(&self, wait: &Value) -> i64 {
        sqlx::query_scalar(
            "select count(*) from run_decision_wait where id=$1 and decision_id is not null",
        )
        .bind(wait_id(wait))
        .fetch_one(&self.pool)
        .await
        .expect("decision count")
    }

    async fn historical_wait(&self, occurrence: i32, decided: bool) -> Value {
        let id: Uuid = sqlx::query_scalar(
            "insert into run_decision_wait \
             (run_id,template_run_request_id,node_id,occurrence,kind,status,revision, \
              action,decision_id,decision_revision,decided_by_principal_id,decided_at, \
              assignees,opened_at,deadline_at,updated_at) \
             select r.id,q.id,'approve',$2,'approval', \
              case when $3 then 'decided' else 'waiting' end, \
              case when $3 then 2 else 1 end, \
              case when $3 then 'approve' end, case when $3 then $4 end, \
              case when $3 then 1 end, case when $3 then q.requested_by_principal_id end, \
              case when $3 then now()-interval '90 minutes' end, \
              '[{\"kind\":\"role\",\"name\":\"admin\"}]'::jsonb, \
              now()-interval '2 hours',now()-interval '1 hour', \
              case when $3 then now()-interval '90 minutes' else now()-interval '2 hours' end \
             from run r join template_run_request q on q.id=r.template_run_request_id \
             where r.id=$1 returning id",
        )
        .bind(self.run)
        .bind(occurrence)
        .bind(decided)
        .bind(Uuid::new_v4())
        .fetch_one(&self.pool)
        .await
        .expect("insert historical decision wait");
        json!({"wait_id": id})
    }

    async fn other_run(&self) -> Uuid {
        let temporal = format!("decision-other-{}", common::unique_suffix());
        let source = sqlx::query(
            "select template_id,template_name,template_revision,body,execution_manifest, \
             requested_by_principal_id from template_run_request where temporal_run_id=$1",
        )
        .bind(&self.temporal)
        .fetch_one(&self.pool)
        .await
        .expect("request provenance");
        let request: Uuid = sqlx::query_scalar(
            "insert into template_run_request \
             (template_id,template_name,template_revision,requested_by_principal_id,body,execution_manifest,status,temporal_run_id) \
             values ($1,$2,$3,$4,$5,$6,'started',$7) returning id",
        )
        .bind(source.get::<Uuid, _>("template_id"))
        .bind(source.get::<String, _>("template_name"))
        .bind(source.get::<i64, _>("template_revision"))
        .bind(source.get::<Uuid, _>("requested_by_principal_id"))
        .bind(source.get::<Value, _>("body"))
        .bind(source.get::<Value, _>("execution_manifest"))
        .bind(&temporal)
        .fetch_one(&self.pool)
        .await
        .expect("second request fixture");
        sqlx::query_scalar(
            "insert into run (temporal_workflow_id,temporal_run_id,workflow_type,status,started_at,template_run_request_id,template_name,template_revision) \
             values ($1,$2,'urm.run-template','running',now(),$3,$4,1) returning id",
        )
        .bind(format!("template-run-{request}"))
        .bind(&temporal)
        .bind(request)
        .bind(source.get::<String, _>("template_name"))
        .fetch_one(&self.pool)
        .await
        .expect("second run fixture")
    }
}
