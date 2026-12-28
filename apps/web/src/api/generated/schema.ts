type FormAnswerValue = string | boolean | number | string[];
export interface Paths {
  '/api/access': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_access_inventory'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/access/eligibility': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    /** Check current actor scope without accepting a command or granting an effect claim. */
    post: Operations['check'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/actions': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /** The worker-owned manifest is the only catalogue for the graph palette. */
    get: Operations['list_actions'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/audit/events': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_audit_events'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/audit/export': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['export_audit_events'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/auth/callback': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * Completes the login flow: verifies `state`, exchanges `code`, verifies the
     *     ID token, resolves a role from the `groups` claim, upserts the principal,
     *     records the login in `audit_event`, and starts an authenticated session.
     * @description Redirects to `/?auth=denied` — and starts no authenticated session — when
     *     none of the principal's groups have a [`migrations/0001_init.sql`]
     *     mapping row.
     */
    get: Operations['callback'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/auth/csrf': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['challenge'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/auth/local/login': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['local_login'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/auth/login': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * Starts the login flow: generates PKCE/CSRF/nonce, stashes them in the
     *     pre-authentication session, and redirects to the provider's authorization
     *     endpoint.
     */
    get: Operations['login'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/auth/logout': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    /**
     * Ends the session server-side ([`Session::flush`]) so the credential is
     *     actually revoked, not merely asked to be forgotten by the client.
     */
    post: Operations['logout'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/auth/me': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['me'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/auth/methods': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['methods'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/branding': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_branding'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/branding/{version}/{asset}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_branding_asset'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/forms': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_forms'];
    put?: never;
    post: Operations['create_form'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/forms/{name}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_form'];
    put: Operations['update_form'];
    post?: never;
    delete: Operations['delete_form'];
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/forms/{name}/publish': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['publish_form'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/notifications': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_notifications'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/notifications/{id}/read': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['mark_notification_read'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/notifications/recipients': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_notification_recipients'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/people': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_people'];
    put?: never;
    post: Operations['create_person_request'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/people/{id}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_person'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/people/{id}/grants': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_access_grants'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/people/{id}/grants/{grant_id}/notices': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_grant_notices'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/people/{id}/retire': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    /**
     * `POST /api/people/{id}/retire` records archival after a configured process
     *     has closed access. The retained offboarding workflow handles mailboxes, not
     *     access mutations; no retirement route can bypass process authorization.
     * @description Retiring an already-retired person is a retry only after a failure: a
     *     `failed` attempt (or no request at all) gets a fresh `pending` request and
     *     a `person.offboarding.retry` audit, while a `completed` one is a `409`
     *     stating there is nothing left to do and a `pending`/`running` one is a
     *     `409` stating the work is already in progress — a second click must not
     *     start the same revocation twice. The person's own `retired_at`,
     *     `retired_by_principal_id` and `retire_reason` are written only on the
     *     first retirement, so a retry cannot re-date or re-attribute the decision.
     */
    post: Operations['retire_person'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/people/requests': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * `GET /api/people/requests` — the approval queue. An author
     *     (`people.create`) sees their own requests, a `people.approve` holder sees
     *     every request and may filter by state; the any-of guard admits both, and the
     *     author scope is a `null` parameter for the approver.
     */
    get: Operations['list_person_requests'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/people/requests/{id}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * `GET /api/people/requests/{id}` — the request card, and the polling
     *     follow-up `POST /api/people` has always offered. It resolves a
     *     `person_request` id and a `person_create_request` id, so the approval card
     *     and the pre-approval follow-up share one shape.
     */
    get: Operations['get_person_request'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/people/requests/{id}/approve': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    /**
     * `POST /api/people/requests/{id}/approve` — only `people.approve`; sends the
     *     request to the source and moves the row to `approved`, `created`/`failed`
     *     after the worker reports. `reason` is optional.
     */
    post: Operations['approve_person_request'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/people/requests/{id}/reject': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    /**
     * `POST /api/people/requests/{id}/reject` — only `people.approve`; closes the
     *     request with a required `reason` and sends nothing to the source.
     */
    post: Operations['reject_person_request'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/providers': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_providers'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/reports/access-grants': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_access_grant_report'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/reports/dead-accounts': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_dead_accounts'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_runs'];
    put?: never;
    /**
     * `POST /api/runs` — the same start as `POST /api/templates/{name}/run`, with
     *     the template name in the body. The route exists so a caller that already has
     *     a template name does not build a path; the `202` body and every failure are
     *     identical.
     */
    post: Operations['start_run'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs/{id}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * `GET /api/runs/{id}` — one run and its ordered steps. A syntactically
     *     invalid id is a 400 (the same boundary answer `people::get_person` gives);
     *     a valid UUID that names no run is a 404.
     */
    get: Operations['get_run'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs/{id}/cancel': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    /**
     * `POST /api/runs/{id}/cancel` — asks that a run in state `running` be
     *     stopped. Only `running` qualifies: a terminal run has nothing to cancel,
     *     and answering `409` with a reason is the honest boundary answer rather than
     *     a silent no-op the caller cannot distinguish from success.
     * @description A syntactically invalid id is a 400, a valid UUID that names no run is a
     *     404. On success both cancellation columns are stamped and an
     *     `audit_event run.cancel_requested` is written **in the same transaction** —
     *     a stamp without its audit record, or the reverse, would let the trail
     *     disagree with the run. The audit target is the run's `temporal_run_id`, the
     *     identifier an operator can search for without the portal.
     *
     *     The handler does not talk to Temporal. It records the request; the worker
     *     observes it (`GET /internal/runs/cancel-requested`) and turns it into an
     *     actual cancellation — the portal cannot reach the engine, and the engine
     *     stays the execution system.
     */
    post: Operations['cancel_run'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs/{id}/data': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post?: never;
    delete: Operations['delete_run_data'];
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs/{id}/decisions': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * `GET /api/runs/{id}/decisions` — the run's waits, fenced to their current
     *     terminal state, with the actions this caller may actually take.
     */
    get: Operations['list_decisions'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs/{id}/decisions/{wait_id}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    /**
     * `POST /api/runs/{id}/decisions/{wait_id}` — records one decision. An exact
     *     retry returns the recorded decision; a changed token, action or revision is
     *     a conflict, and a token that already decided another wait is refused.
     */
    post: Operations['decide'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs/{id}/events': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * `GET /api/runs/{id}/events` — the run detail page's live-update path, a
     *     Server-Sent Events stream behind [`RunsRead`]. A syntactically invalid id
     *     is a 400 and a valid UUID that names no run is a 404, both answered before
     *     the response switches to a 200 stream: a missing run must not look like a
     *     stream that simply has nothing to say yet.
     * @description The handler reads the run once (so a missing run fails before streaming)
     *     and hands a clone of the pool to a producer task; the response body is the
     *     channel's receiver. Events, in order: `open` (the announced bound and poll
     *     interval), then `run`/`step` deltas as they change, then exactly one `end`
     *     whose `reason` is `finished` (terminal run), `bound` (lifetime reached) or
     *     `error` (a read failed mid-stream). The 15-second keep-alive is emitted by
     *     the SSE layer, not the producer, so the browser sees liveness even while a
     *     run has nothing new to report.
     */
    get: Operations['run_events'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs/{id}/forms/{wait_id}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_run_form_wait'];
    put?: never;
    post: Operations['submit_form'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs/{id}/graph': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * Preserve both run visibility and the template-content read permission. The
     *     snapshot and cleanup marker are read in one statement, never from authoring.
     */
    get: Operations['get_run_graph'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs/{id}/steps/{step_id}/logs': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * `GET /api/runs/{id}/steps/{step_id}/logs` — one ordered page of a step
     *     attempt's log, behind [`RunsRead`] (`migrations/0001_init.sql`).
     * @description The read is a keyset walk over the log's primary key
     *     `(step_id, attempt, seq)`: rows with `seq > after`, ascending, so
     *     a caller walking pages neither repeats nor skips a line even while the
     *     worker keeps appending. `after` omitted starts at the first line;
     *     `attempt` omitted follows the latest recorded attempt. A page asks for
     *     `limit + 1` rows: the extra row proves `has_more` without a second count.
     *     `next_after` is the last returned line's `seq` on any non-empty page — even
     *     when `has_more` is false, so a live follow can reconnect from the last line
     *     it saw — and an empty page echoes the request's `after` back unless both
     *     stream classes were cleaned, in which case the cursor is null.
     *
     *     A syntactically invalid id is a 400, as is a negative `after`, an `attempt`
     *     below 1 and a `limit` outside `1..=500`; a valid id whose run or step does
     *     not exist is a 404 — the log of a step the run never reported is not an
     *     empty log.
     */
    get: Operations['get_run_step_logs'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs/{id}/steps/{step_id}/tools': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * `GET /api/runs/{id}/steps/{step_id}/tools?attempt=N` — одна страница результатов
     *     одной попытки, за [`RunsRead`]. Порядок — `invocation` по возрастанию,
     *     максимум 64 строки. `cleaned_at` показывает очищенную попытку.
     */
    get: Operations['list_run_tool_results'];
    put?: never;
    post?: never;
    /**
     * `DELETE /api/runs/{id}/steps/{step_id}/tools?attempt=N` — удаляет **все**
     *     результаты одной попытки одного шага, за отдельным `runs.tools.cleanup`.
     *     Требует завершённого запуска (`succeeded`/`failed`/`canceled`) — иначе 409;
     *     подтверждение именем запуска обязательно — иначе 400. Ответ 204, повтор 204.
     */
    delete: Operations['delete_run_tool_results'];
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs/{id}/steps/{step_id}/tools/{invocation}/artifacts/{ordinal}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['download_run_tool_artifact'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/runs/{id}/steps/{step_id}/tools/{invocation}/output': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * `GET /api/runs/{id}/steps/{step_id}/tools/{invocation}/output?attempt=N&stream=...`
     *     — скачивание одного захваченного потока, за [`RunsRead`]. Очищенная попытка
     *     — 410, отсутствующий результат — 404. Имя файла выводится из UUID запуска,
     *     попытки, номера и потока и никогда не берётся из имени шага или инструмента.
     */
    get: Operations['download_run_tool_output'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/secrets': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_secrets'];
    put?: never;
    post: Operations['create_secret'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/secrets/{name}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post?: never;
    delete: Operations['delete_secret'];
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/settings/branding': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put: Operations['put_branding'];
    post?: never;
    delete: Operations['reset_branding'];
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/settings/group-role-mappings': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_group_role_mappings'];
    put: Operations['put_group_role_mappings'];
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/settings/install-vars': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_install_vars'];
    /**
     * Replaces the whole configuration: the schema and the values, with the audit
     *     row in one transaction. `PUT` returns the stored state, so the caller sees
     *     the defaults the next run will freeze.
     */
    put: Operations['put_install_vars'];
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/settings/principals': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * Settings-owned principal lookup for grant administration: the actor needs
     *     only `settings.manage`, never `templates.publish`. The shared read query is
     *     the same one the notification rule editor uses; this entrypoint owns its
     *     own guard and route.
     */
    get: Operations['list_principals'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/settings/retention': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_policy'];
    put: Operations['put_policy'];
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/settings/retention/history': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['history'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/settings/retention/preview': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['preview'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/settings/roles': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_roles'];
    put?: never;
    post: Operations['create_role'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/settings/roles/{name}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put: Operations['update_role'];
    post?: never;
    delete: Operations['delete_role'];
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_sources'];
    put?: never;
    post: Operations['create_source'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_source'];
    put: Operations['update_source'];
    post?: never;
    delete: Operations['delete_source'];
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/groups': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_source_groups'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/resources/batches': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['create'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/resources/batches/{id}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_resource_batch'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/resources/batches/{id}/confirm': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['confirm'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/resources/batches/{id}/retry': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['retry'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/resources/batches/{id}/stop': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['stop'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/resources/grants': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['grants'];
    put: Operations['put_grant'];
    post?: never;
    delete: Operations['delete_grant'];
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/resources/operations': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['plan'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/resources/operations/{id}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_resource_operation'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/resources/operations/{id}/execute': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['execute'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/resources/read': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['submit'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/resources/reads/{id}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_ticket'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/{name}/sync': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    /**
     * `POST /api/sources/{name}/sync` — request an out-of-band sync of one source.
     * @description Stamps `sync_requested_at = now()` and returns `202` with that time; the
     *     worker drains pending sources on its own short tick and triggers the
     *     source's schedule immediately. A source with a request already pending is
     *     **not** stamped again: a second request is a `409`, because the pending one
     *     is already going to be picked up and re-stamping would only move the
     *     "when did the operator ask" evidence forward.
     *
     *     The row is locked (`for update`) before the pending check, so two
     *     concurrent requests cannot both read "no pending request" and both stamp;
     *     the second one blocks, observes the first stamp, and gets the `409`.
     */
    post: Operations['request_source_sync'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/sources/groups/choices': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_group_sources'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/telemetry/config': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['telemetry_config'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/telemetry/rum': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['ingest_rum'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/templates': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_templates'];
    put?: never;
    post: Operations['create_template'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/templates/{name}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_template'];
    put: Operations['update_template'];
    post?: never;
    delete: Operations['delete_template'];
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/templates/{name}/dry-run': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['dry_run_template'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/templates/{name}/preflight': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    /**
     * `POST /api/templates/{name}/preflight` — check declared launch fields
     *     against the URM registry before a run exists. The checks are deliberately a
     *     closed registry vocabulary (`account_login`, `account_mail`), not arbitrary
     *     plugin calls: the API never talks to a directory or mailbox, and the worker
     *     keeps its existing late-form plugin checks.
     */
    post: Operations['preflight_template'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/templates/{name}/publish': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['publish_template'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/templates/{name}/publish/preview': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['preview_publication'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/templates/{name}/run': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['run_template'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/templates/{name}/run-form': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['get_run_form'];
    put?: never;
    post?: never;
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/templates/{name}/schedules': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /**
     * `GET /api/templates/{name}/schedules` — the template's schedules, oldest
     *     first. An unknown template is `404`, never an empty list: the SPA must not
     *     render "no schedules" for a name that does not exist.
     */
    get: Operations['list_template_schedules'];
    put?: never;
    /**
     * `POST /api/templates/{name}/schedules` — creates one schedule. The cadence
     *     is bounded and the variables are validated exactly as a manual run validates
     *     them ([`prepare_run`]), so a schedule can only be created for a template
     *     with a published version that accepts this variable set. The insert and its
     *     audit row commit together.
     */
    post: Operations['create_template_schedule'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/templates/{name}/schedules/{id}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post?: never;
    /**
     * `DELETE /api/templates/{name}/schedules/{id}` — removes one schedule. A
     *     schedule that does not belong to `name` (or does not exist) is a `404`. The
     *     delete and its audit row commit together; run history keeps its
     *     `run.schedule_id` (no foreign key).
     */
    delete: Operations['delete_template_schedule'];
    options?: never;
    head?: never;
    /**
     * `PATCH /api/templates/{name}/schedules/{id}` — enables or disables one
     *     schedule. A schedule that does not belong to `name` (or does not exist) is a
     *     `404`. The update and its audit row commit together.
     */
    patch: Operations['update_template_schedule'];
    trace?: never;
  };
  '/api/templates/graph/rename-node': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post: Operations['rename_graph_node'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/tokens': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get: Operations['list_tokens'];
    put?: never;
    post: Operations['create_token'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/tokens/{id}': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    get?: never;
    put?: never;
    post?: never;
    delete: Operations['revoke_token'];
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
  '/api/v1/mcp': {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    /** @description MCP Streamable HTTP is POST-only; GET (SSE) is not offered by this MVP. */
    get: Operations['method_not_allowed'];
    put?: never;
    /** @description One JSON-RPC 2.0 request: initialize, ping, tools/list or tools/call. A request without `id` is a notification and answers 202. */
    post: Operations['rpc'];
    delete?: never;
    options?: never;
    head?: never;
    patch?: never;
    trace?: never;
  };
}
export interface Components {
  schemas: {
    AccessEligibility: {
      eligible: boolean;
      reason: Components['schemas']['AccessEligibilityReason'] | null;
    };
    AccessEligibilityInput:
      | {
          /** Format: uuid */
          account_id: string;
          /** @enum {string} */
          action: 'access.grant';
          /** Format: uuid */
          group_id: string;
          /** Format: uuid */
          person_id: string;
        }
      | {
          /** Format: uuid */
          account_id: string;
          /** @enum {string} */
          action: 'access.adopt';
          /** Format: uuid */
          group_id: string;
          /** Format: uuid */
          person_id: string;
        }
      | {
          /** @enum {string} */
          action: 'access.renew';
          /** Format: uuid */
          grant_id: string;
          /** Format: uuid */
          person_id: string;
        }
      | {
          /** @enum {string} */
          action: 'access.revoke';
          /** Format: uuid */
          grant_id?: string | null;
          /** Format: uuid */
          person_id: string;
          scope: Components['schemas']['RevokeScope'];
        };
    /** @enum {string} */
    AccessEligibilityReason:
      | 'target_unavailable'
      | 'accepted_receipt_missing'
      | 'managed_access_unavailable'
      | 'no_targets';
    /**
     * @description One account-in-group as the SPA reads it. `id` is the stable
     *     `account_id:group_id` pair key; `grant` is the latest relevant grant, or
     *     `null` for an observed-only membership. `observed_at` is the source's last
     *     accepted membership snapshot, whether present or absent (never a URM action time);
     *     `account_absent_since` marks an account the sync no longer finds.
     */
    AccessEntry: {
      /** Format: date-time */
      account_absent_since: string | null;
      account_external_id: string;
      account_id: string;
      account_locator_dn: string | null;
      account_name: string;
      /** Format: int64 */
      active_grant_count: number;
      grant: Components['schemas']['AccessGrantItem'] | null;
      group_external_id: string;
      group_id: string;
      group_locator_dn: string | null;
      group_name: string;
      id: string;
      management_available: boolean;
      management_unavailable_reason: string | null;
      observed: boolean;
      /** Format: date-time */
      observed_at: string | null;
      person_id: string;
      person_name: string;
      source_id: string;
      source_name: string;
    };
    /**
     * @description One grant as the SPA reads it. `state` is derived, never stored: a grant
     *     is `revoked` once revoked, otherwise `expired` once its window has passed,
     *     otherwise `active`; an indefinite grant has no window and stays `active`
     *     until revoked. `expires_at` is `null` for an indefinite grant, and
     *     `granted_by` and the other nullable times are always present on the wire
     *     (`null` when there is none) — the "required but nullable" shape
     *     `people::AccountDetail` uses.
     */
    AccessGrantItem: {
      account_id: string;
      account_locator_dn: string | null;
      account_login?: string | null;
      /** Format: date-time */
      applied_at: string | null;
      apply_error: string | null;
      /**
       * @description What URM did or owes in the directory: `pending` when the source allows
       *     writes and the membership still has to be added, `applied` once it has
       *     been, `recorded` when the source does not allow writes and the grant
       *     only exists here, `failed` when the write was attempted and failed.
       */
      apply_state: string;
      /** Format: date-time */
      expires_at: string | null;
      /** Format: date-time */
      granted_at: string;
      granted_by: Components['schemas']['GrantedBy'] | null;
      group_external_id: string;
      group_id: string;
      group_locator_dn: string | null;
      group_name?: string | null;
      id: string;
      /** Format: date-time */
      membership_removed_at: string | null;
      notice_policy: Components['schemas']['GrantNoticePolicy'] | null;
      /**
       * @description Who owns the membership revocation may remove: `urm` (URM's directory
       *     write created it), `adopted` (an operator explicitly adopted an observed
       *     membership), or `unknown` (no proven ownership; revocation never removes
       *     it). Always present on the wire.
       */
      ownership: string;
      person_id: string;
      remove_error: string | null;
      /**
       * @description `manual` for an operator's revocation, `expired` when the lifecycle
       *     closed the window; `null` while the grant is live.
       */
      revoke_reason: string | null;
      /** Format: date-time */
      revoked_at: string | null;
      /**
       * @description Whether the source's config lets URM write back to the directory, read
       *     with a text comparison so a malformed value can never error the read.
       */
      source_allows_writes: boolean;
      source_id: string;
      source_name: string;
      state: string;
      /** @description A claimed external operation has no confirmed successful result. No automatic retry is safe. */
      write_in_flight: boolean;
    };
    AccessGrantList: {
      items: Components['schemas']['AccessGrantItem'][];
      /** Format: int64 */
      limit: number;
      /** Format: int64 */
      offset: number;
      /**
       * Format: int64
       * @description Counts every grant of the person, ignoring `limit`/`offset`.
       */
      total: number;
    };
    AccessGrantReportItem: {
      account_external_id: string;
      account_id: string;
      account_locator_dn: string | null;
      /** Format: date-time */
      applied_at: string | null;
      apply_error: string | null;
      apply_state: string;
      /**
       * Format: date-time
       * @description `null` for an indefinite grant. The report classifies by window, so an
       *     indefinite grant is excluded from every state and never appears here;
       *     the nullability keeps the response honest about the schema.
       */
      expires_at: string | null;
      /** Format: date-time */
      granted_at: string;
      group_external_id: string;
      group_id: string;
      group_locator_dn: string | null;
      id: string;
      login: string | null;
      /** Format: date-time */
      membership_removed_at: string | null;
      notice_policy: Components['schemas']['GrantNoticePolicy'] | null;
      person_id: string;
      person_name: string;
      remove_error: string | null;
      revoke_reason: string | null;
      /** Format: date-time */
      revoked_at: string | null;
      source_id: string;
      source_name: string;
      state: string;
    };
    AccessGrantReportList: {
      items: Components['schemas']['AccessGrantReportItem'][];
      /** Format: int64 */
      total: number;
    };
    AccessInventoryPage: {
      items: Components['schemas']['AccessEntry'][];
      /** Format: int64 */
      limit: number;
      /** Format: int64 */
      offset: number;
      /** @description Source choices in this person's scope (or the whole inventory), not only this page. */
      sources: Components['schemas']['AccessSourceChoice'][];
      /**
       * Format: int64
       * @description Counts every row matching the filters, ignoring `limit`/`offset`, read
       *     from the same REPEATABLE READ snapshot as `items`.
       */
      total: number;
    };
    AccessSourceChoice: {
      id: string;
      name: string;
    };
    /**
     * @description One of a person's accounts, plus its own source's `capabilities` — passed
     *     through as `source.capabilities` stores it (`null` when the source has
     *     never reported any), never defaulted to `{}` or otherwise invented.
     */
    AccountDetail: {
      /**
       * Format: date-time
       * @description When `internal::sync_people` last found this account
       *     missing from its source's batch, `null` while it is still present.
       *     Always present on the wire, same "required but nullable" shape as
       *     `capabilities` above — a card that omitted this key on a live
       *     account could not be told apart from one that forgot to ask.
       */
      absent_since: string | null;
      attributes: unknown;
      /**
       * @description Always present on the wire (never omitted), `null` when the source
       *     has never reported capabilities — nullable, not optional.
       */
      capabilities: unknown;
      external_id: string;
      groups: Components['schemas']['GroupSummary'][];
      id: string;
      locator_dn: string | null;
      management_available: boolean;
      management_unavailable_reason: string | null;
      /** Format: date-time */
      observed_at: string | null;
      source_id: string;
      source_name: string;
    };
    ActionSummary: {
      content_digest: string;
      description?: string | null;
      distribution_version?: string | null;
      form_check: boolean;
      inputs_schema?: unknown;
      name: string;
      outputs_schema?: unknown;
      package: string;
      provider_kinds: string[];
      undo?: string | null;
    };
    ApiTokenSummary: {
      /** Format: date-time */
      created_at: string;
      expires_at?: string | null;
      /** Format: uuid */
      id: string;
      last_used_at?: string | null;
      name: string;
      permissions: string[];
      revoked_at?: string | null;
    };
    /** @enum {string} */
    ArtifactUnavailableReason:
      | 'not_found'
      | 'not_regular'
      | 'too_large'
      | 'read_failed'
      | 'sensitive_content'
      | 'attempt_limit'
      | 'not_captured';
    /** @description The acting principal, joined from `audit_event.actor_principal_id`. */
    AuditActor: {
      display_name: string;
      subject: string;
    };
    AuditEventList: {
      items: Components['schemas']['AuditEventSummary'][];
      /**
       * Format: int64
       * @description Counts every event matching the filters, ignoring `limit`/`offset` —
       *     the pagination denominator the SPA renders.
       */
      total: number;
    };
    AuditEventSummary: {
      action: string;
      actor: Components['schemas']['AuditActor'] | null;
      /**
       * @description Exact grant UUID when a grant audit event targets a grant owned by the
       *     filtered person; omitted otherwise and always omitted without `person_id`.
       */
      grant_id?: string | null;
      id: string;
      /** Format: date-time */
      occurred_at: string;
      /**
       * @description Internal run UUID when proven for the person: a run event's stored
       *     `run_id`, or a grant create/revoke event's unambiguous matching process
       *     command run. Omitted otherwise and always omitted without `person_id`.
       */
      run_id?: string | null;
      target: string;
      /** @description Readable target when the caller can read the referenced object. */
      target_label?: string | null;
    };
    AuthMethods: {
      end_session_endpoint?: string | null;
      local: boolean;
      oidc: boolean;
    };
    BatchAttempt: {
      /** Format: uuid */
      id: string;
      /** Format: uuid */
      operation_id: string | null;
      /** Format: int32 */
      ordinal: number;
      planning_failure: string | null;
      ticket: Components['schemas']['BatchOperationView'] | null;
    };
    BatchItem: {
      attempts: Components['schemas']['BatchAttempt'][];
      /** Format: uuid */
      id: string;
      operation: string;
      /** Format: int32 */
      ordinal: number;
      target: Components['schemas']['ResourceTarget'];
    };
    BatchOperationView: {
      error: Components['schemas']['ResourceReadError'] | null;
      guarantee: Components['schemas']['ResourceGuarantee'];
      /** Format: uuid */
      id: string;
      operation: string;
      plan: Components['schemas']['ResourcePlan'];
      result: Components['schemas']['ResourceOperationResult'] | null;
      /** Format: uuid */
      source_id: string;
      source_name: string;
      status: Components['schemas']['OperationStatus'];
      target: Components['schemas']['ResourceTarget'];
      temporal_run_id: string | null;
    };
    BatchRound: {
      /** Format: uuid */
      id: string;
      members: Components['schemas']['BatchRoundMember'][];
      /** Format: int32 */
      ordinal: number;
      state: string;
    };
    BatchRoundAction: {
      /** Format: int64 */
      revision: number;
      /** Format: uuid */
      round_id: string;
    };
    BatchRoundMember: {
      admission: string;
      /** Format: uuid */
      attempt_id: string;
      denial_code: string | null;
      /** Format: uuid */
      item_id: string;
    };
    BatchSelection:
      | {
          /** @enum {string} */
          kind: 'ticket';
          operation: string;
          /** Format: uuid */
          operation_id: string;
          target: Components['schemas']['ResourceTarget'];
        }
      | {
          /** @enum {string} */
          kind: 'request';
          /** Format: uuid */
          observation_id?: string | null;
          request: Components['schemas']['ResourceOperationRequest'];
        };
    BatchTicket: {
      /** Format: int32 */
      concurrency: number;
      /** Format: uuid */
      id: string;
      items: Components['schemas']['BatchItem'][];
      /** Format: int64 */
      revision: number;
      rounds: Components['schemas']['BatchRound'][];
      /** Format: uuid */
      source_id: string;
    };
    Branding: {
      custom_favicon: boolean;
      custom_logo: boolean;
      dark_foreground: string;
      dark_primary: string;
      favicon_url: string;
      light_foreground: string;
      light_primary: string;
      logo_url: string;
      /** Format: uuid */
      version: string;
    };
    BrandingInput: {
      dark_primary: string;
      /**
       * @description Same PNG limits as the logo; sanitized to a thumbnail up to 64 pixels.
       *     Omit or null keeps the favicon; an empty string clears it.
       */
      favicon_base64?: string | null;
      light_primary: string;
      /**
       * @description Base64 PNG, at most 256 KiB decoded, 1024 per dimension and 1 megapixel.
       *     Omit or null keeps the logo; an empty string clears it.
       */
      logo_base64?: string | null;
    };
    /**
     * @description The principal who asked for a cancellation, joined from
     *     `run.cancel_requested_by_principal_id`. Same `subject`/`display_name` pair
     *     the audit trail shows for an actor.
     */
    CancelRequestedBy: {
      display_name: string;
      subject: string;
    };
    CreateBatchInput: {
      /** Format: int32 */
      concurrency: number;
      idempotency_key: string;
      items: Components['schemas']['BatchSelection'][];
    };
    CreatedApiToken: {
      /** Format: date-time */
      created_at: string;
      expires_at?: string | null;
      /** Format: uuid */
      id: string;
      name: string;
      permissions: string[];
      /** @description The only response that ever carries the plaintext credential. */
      token: string;
    };
    CreateFormInput: {
      name: string;
      schema: unknown;
    };
    CreatePersonRequestInput: {
      given_name: string;
      login: string;
      mail: string;
      password?: string | null;
      source_name: string;
      surname: string;
    };
    CreateRoleInput: {
      /** @description Lowercase slug, e.g. `finance-approver`. */
      name: string;
      /** @description Non-empty subset of the caller's live permissions. */
      permissions: string[];
    };
    CreateSecretInput: {
      name: string;
      value: string;
    };
    CreateTemplateInput: {
      body: unknown;
      name: string;
    };
    /**
     * @description `POST /api/templates/{name}/schedules` request body.
     *
     *     `every_seconds` is documented as an integer but deserialised loosely so a
     *     non-integer reaches the handler and is refused with the same `400` an
     *     out-of-range value gets, instead of the extractor's generic `422`.
     */
    CreateTemplateScheduleInput: {
      enabled?: boolean;
      /** Format: int32 */
      every_seconds: number;
      /**
       * Format: int64
       * @description The revision returned by run-form; reject stale input before storing secrets.
       */
      expected_revision: number;
      variables?: {
        [key: string]: FormAnswerValue;
      };
    };
    CreateTokenInput: {
      /** @description Absent means the token does not expire on its own. */
      expires_at?: string | null;
      /** @description Human label shown in the token list; never part of authentication. */
      name: string;
      /** @description Non-empty subset of the caller's live permissions. */
      permissions: string[];
    };
    CsrfChallenge: {
      csrf_token: string;
    };
    DeadAccountItem: {
      account_expires_at?: string | null;
      account_id: string;
      /** Format: int64 */
      bad_password_count?: number | null;
      /** Format: int64 */
      days_inactive?: number | null;
      display_name?: string | null;
      external_id: string;
      last_login_at?: string | null;
      locator_dn: string | null;
      locked_at?: string | null;
      login: string | null;
      never_logged_in: boolean;
      /**
       * @description Canonical directory metrics from `account.attributes`. Each value is
       *     reported only when the source provided it and it parses; otherwise it is
       *     `null`, never a guess and never a portal substitute.
       */
      password_changed_at?: string | null;
      password_must_change?: boolean | null;
      person_id?: string | null;
      person_name?: string | null;
      source_id: string;
      source_name: string;
    };
    DeadAccountList: {
      items: Components['schemas']['DeadAccountItem'][];
      /** Format: int64 */
      total: number;
    };
    DecisionInput: {
      action: Components['schemas']['WaitAction'];
      /** Format: uuid */
      decision_id: string;
      /** Format: int64 */
      expected_revision: number;
    };
    /** @enum {string} */
    DecisionKind: 'approval' | 'pause';
    DecisionWaitItem: {
      action?: Components['schemas']['WaitAction'] | null;
      /**
       * @description The actions this caller may take on this wait right now. An empty list
       *     never authorizes a mutation; it only says nothing is permitted.
       */
      allowed_actions: Components['schemas']['WaitAction'][];
      /** Format: date-time */
      deadline_at?: string | null;
      kind: Components['schemas']['DecisionKind'];
      node_id: string;
      /** Format: int32 */
      occurrence: number;
      /** Format: date-time */
      opened_at: string;
      /** Format: int64 */
      revision: number;
      /** Format: uuid */
      run_id: string;
      status: Components['schemas']['WaitStatus'];
      /** Format: uuid */
      wait_id: string;
    };
    DecisionWaitList: {
      items: Components['schemas']['DecisionWaitItem'][];
    };
    DeleteRunDataInput: {
      confirm_run_id: string;
    };
    /** @description Тело `DELETE`: подтверждение точным UUID запуска. Несовпадение — 400. */
    DeleteRunToolResultsInput: {
      confirm_run_id: string;
    };
    FormDetail: {
      /** Format: date-time */
      created_at: string;
      id: string;
      name: string;
      published: boolean;
      /** Format: int64 */
      revision: number;
      schema: unknown;
      title: string;
      /** Format: date-time */
      updated_at: string;
    };
    FormList: {
      items: Components['schemas']['FormSummary'][];
      /** Format: int64 */
      total: number;
    };
    FormSummary: {
      id: string;
      name: string;
      published: boolean;
      /** Format: int64 */
      revision: number;
      title: string;
      /** Format: date-time */
      updated_at: string;
    };
    /**
     * @description One rejected rule: a stable machine code, the JSON-Pointer address and the
     *     human message. The cross-language contract the SPA and the form renderer
     *     read.
     */
    FormViolation: {
      code: string;
      message: string;
      path: string;
    };
    FormViolations: {
      message: string;
      violations: Components['schemas']['FormViolation'][];
    };
    FormWait: {
      /** Format: int32 */
      attempt: number;
      /** Format: date-time */
      deadline_at?: string | null;
      /** Format: int64 */
      delivery_revision: number;
      diagnostics?: unknown;
      initial_values?: {
        [key: string]: FormAnswerValue;
      } | null;
      journal?: unknown;
      node_id: string;
      /** Format: date-time */
      opened_at: string;
      outcome?: string | null;
      /** Format: int64 */
      revision: number;
      /** Format: uuid */
      run_id: string;
      schema: unknown;
      status: string;
      /** Format: uuid */
      step_id: string;
      /** Format: uuid */
      submission_id?: string | null;
      /** Format: uuid */
      successor_id?: string | null;
      temporal_run_id: string;
      temporal_workflow_id: string;
      values?: {
        [key: string]: FormAnswerValue;
      } | null;
      /** Format: uuid */
      wait_id: string;
    };
    /**
     * @description The granting principal, joined from `access_grant.granted_by_principal_id`
     *     — the same "actor" shape `audit.rs` exposes.
     */
    GrantedBy: {
      display_name: string;
      id: string;
      subject: string;
    };
    GrantNoticeDeliveryItem: {
      /** Format: date-time */
      created_at: string;
      current: boolean;
      id: string;
      mail_to: string | null;
      reason: string | null;
      recipient_key: string;
      /** Format: date-time */
      sent_at: string | null;
      stage_id: string;
      state: Components['schemas']['GrantNoticeDeliveryState'];
      window_id: string;
    };
    GrantNoticeDeliveryPage: {
      items: Components['schemas']['GrantNoticeDeliveryItem'][];
    };
    /** @enum {string} */
    GrantNoticeDeliveryState:
      'pending' | 'sending' | 'sent' | 'failed' | 'uncertain' | 'invalidated';
    GrantNoticePolicy: {
      stages: Components['schemas']['GrantNoticeStage'][];
    };
    GrantNoticeRecipients:
      | {
          /** @enum {string} */
          kind: 'holder';
        }
      | {
          /** @enum {string} */
          kind: 'manager';
        }
      | {
          addresses: string[];
          /** @enum {string} */
          kind: 'addresses';
        };
    GrantNoticeStage: {
      body: string;
      id: string;
      recipients: Components['schemas']['GrantNoticeRecipients'];
      /** Format: uuid */
      source_id: string;
      subject: string;
      timing: Components['schemas']['GrantNoticeTiming'];
    };
    GrantNoticeTiming:
      | {
          /** @enum {string} */
          kind: 'before_expiry';
          /** Format: int32 */
          offset_seconds: number;
        }
      | {
          /** @enum {string} */
          kind: 'expired';
        };
    /**
     * @description A target row grants one operation on one target; a destination row grants
     *     one operation the right to place its object into one container type.
     * @enum {string}
     */
    GrantScope: 'target' | 'destination';
    /** @enum {string} */
    GrantTarget: 'object' | 'collection';
    /**
     * @description One graph validation violation as the save routes report it: the node the
     *     finding is attached to (`null` for a graph-level one), the stable machine
     *     code, the JSON-Pointer address and the human message.
     */
    GraphViolation: {
      code: string;
      message: string;
      node_id?: string | null;
      path: string;
    };
    /**
     * @description The `422` body of a rejected template body: every violation, plus the first
     *     violation's message as the top-level `message` for callers that show one.
     */
    GraphViolations: {
      message: string;
      violations: Components['schemas']['GraphViolation'][];
    };
    GroupRoleMapping: {
      group_name: string;
      role: string;
    };
    GroupSourceChoice: {
      id: string;
      name: string;
    };
    GroupSummary: {
      external_id: string;
      id: string;
      locator_dn: string | null;
    };
    /** @description One install configuration: the closed schema and its typed values. */
    InstallConfiguration: {
      /**
       * @description The closed form-schema subset (`docs/en/forms.md`); every property is
       *     nonsecret and never names a source.
       */
      schema: unknown;
      /**
       * @description Values for `schema`. `PUT` stores the resolved map with declared
       *     defaults applied, which is what a run freezes.
       */
      values: unknown;
    };
    LocalLogin: {
      csrf_token: string;
      password: string;
      username: string;
    };
    /**
     * @description One of a person's mailboxes, linked to the person through an account whose
     *     address, local-part, or login matches the mailbox case-insensitively.
     */
    MailboxOnPerson: {
      address: string;
      enabled: boolean;
      id: string;
      /** Format: int64 */
      quota_bytes?: number | null;
      /** Format: int64 */
      used_bytes?: number | null;
    };
    /**
     * @description One notification as its owner reads it. `read_at` is `null` until the
     *     owner marks it read; the original value survives a repeated mark.
     */
    NotificationItem: {
      body: string;
      /** Format: date-time */
      created_at: string;
      event: string;
      id: string;
      read_at?: string | null;
      rule_id: string;
      run_id: string;
      subject: string;
    };
    /**
     * @description One page of the owner's notifications plus the two counts the portal badge
     *     needs: everything matching the filter and everything unread.
     */
    NotificationList: {
      items: Components['schemas']['NotificationItem'][];
      /** Format: int64 */
      total: number;
      /** Format: int64 */
      unread_count: number;
    };
    /**
     * @description One selectable principal: the one canonical `id`/`display_name` option the
     *     notification rule editor and the settings grant picker both render.
     */
    NotificationRecipient: {
      display_name: string;
      id: string;
    };
    NotificationRecipientList: {
      items: Components['schemas']['NotificationRecipient'][];
      /** Format: int64 */
      total: number;
    };
    /**
     * @description The person's current offboarding request, as the card reads it. `run_id` is
     *     the internal `run` id (resolved by joining on `temporal_run_id`), `null`
     *     until the worker starts the request — always present on the wire, same
     *     "required but nullable" shape as `AccountDetail::capabilities`.
     */
    OffboardingSummary: {
      /** Format: date-time */
      created_at: string;
      id: string;
      run_id: string | null;
      state: string;
    };
    /** @enum {string} */
    OperationStatus: 'planned' | 'queued' | 'running' | 'succeeded' | 'failed' | 'unknown';
    OperationTicket: {
      error: Components['schemas']['ResourceReadError'] | null;
      /** Format: uuid */
      id: string;
      plan: Components['schemas']['ResourcePlan'];
      request: Components['schemas']['ResourceOperationRequest'];
      result: Components['schemas']['ResourceOperationResult'] | null;
      /** Format: uuid */
      source_id: string;
      status: Components['schemas']['OperationStatus'];
      temporal_run_id: string | null;
    };
    /** @enum {string} */
    PayloadCleanupUnavailableReason:
      'running' | 'identity_unavailable' | 'lifecycle_pending' | 'resource_operation_retained';
    PeopleList: {
      items: Components['schemas']['PersonSummary'][];
      /** Format: int64 */
      limit: number;
      /** Format: int64 */
      offset: number;
      /** Format: int64 */
      total: number;
    };
    /**
     * @description The tracked outcome of a create request. `person_id`/`error` are always
     *     present on the wire (`null` while the request is `pending`) — same
     *     "required but nullable" shape as `AccountDetail::capabilities`, so the SPA
     *     can tell "not created yet" from "field forgotten". `source_name` is the
     *     public identifier: the row keeps the resolved UUID internally, but the wire
     *     never leaks one the caller cannot map back to a source.
     */
    PersonCreateRequest: {
      /** Format: date-time */
      created_at: string;
      error: string | null;
      id: string;
      login: string;
      person_id: string | null;
      source_name: string;
      state: string;
    };
    PersonDetail: {
      accounts: Components['schemas']['AccountDetail'][];
      /** Format: date-time */
      created_at: string;
      disabled?: boolean;
      display_name: string;
      id: string;
      mailboxes: Components['schemas']['MailboxOnPerson'][];
      primary_source_id: string;
      primary_source_name: string;
      retirement: Components['schemas']['PersonRetirement'] | null;
    };
    /**
     * @description A request to create a person, either awaiting approval (`person_request`)
     *     or sent to a source (`person_create_request`). The approval list and the
     *     status endpoint return the same fields.
     *     `payload` never appears: the encrypted password stays server-side.
     */
    PersonRequest: {
      /** Format: date-time */
      decided_at: string | null;
      decided_by: Components['schemas']['RequestActor'] | null;
      error: string | null;
      given_name: string;
      id: string;
      login: string;
      mail: string;
      person_id: string | null;
      reason: string | null;
      /** Format: date-time */
      requested_at: string;
      requested_by: Components['schemas']['RequestActor'] | null;
      source_name: string;
      source_request_id: string | null;
      state: string;
      surname: string;
    };
    /**
     * @description The trimmed, validated body of a decision (`approve`/`reject`). `reason` is
     *     optional for an approval and required for a rejection; a blank value is
     *     "absent" either way.
     */
    PersonRequestDecisionInput: {
      reason?: string | null;
    };
    PersonRequestList: {
      items: Components['schemas']['PersonRequest'][];
      /** Format: int64 */
      limit: number;
      /** Format: int64 */
      offset: number;
      /** Format: int64 */
      total: number;
    };
    /**
     * @description The retirement of a person: who ended it, when and why, plus the latest
     *     offboarding attempt. `retired_at` is the only mandatory field; the rest are
     *     present and nullable so a card can tell "no reason recorded" from a field
     *     the API forgot to send.
     */
    PersonRetirement: {
      offboarding: Components['schemas']['OffboardingSummary'] | null;
      reason: string | null;
      /** Format: date-time */
      retired_at: string;
      retired_by_principal_id: string | null;
    };
    PersonSummary: {
      /** Format: date-time */
      created_at: string;
      disabled?: boolean | null;
      display_name: string;
      email?: string | null;
      id: string;
      login?: string | null;
      primary_source_id: string;
      primary_source_name: string;
      /**
       * Format: date-time
       * @description When the person was retired, `null` while they are active. Always
       *     present on the wire (`null`, not omitted) so the list can mark a
       *     retired person without a second request.
       */
      retired_at: string | null;
    };
    PlanInput: {
      idempotency_key: string;
      /** Format: uuid */
      observation_id?: string | null;
      request: Components['schemas']['ResourceOperationRequest'];
    };
    PreflightIssue: {
      code: string;
      field: string;
      message: string;
    };
    PreflightResult: {
      issues: Components['schemas']['PreflightIssue'][];
      valid: boolean;
    };
    PreviewPublicationInput: {
      /** Format: int64 */
      expected_revision: number;
    };
    PreviewPublicationOutput: {
      candidate_fingerprint: string;
      changed: boolean;
      /** Format: int64 */
      revision: number;
    };
    /**
     * @description The authenticated principal's identity and role from the session, plus the
     *     current role's effective permissions from the same catalog used by `Guard`.
     */
    Profile: {
      display_name: string;
      permissions: string[];
      role?: string | null;
      subject: string;
    };
    ProviderSummary: {
      config_schema: unknown;
      content_digest: string;
      distribution_version?: string | null;
      kind: string;
      package: string;
      resources?: Components['schemas']['ResourceProviderSpec'] | null;
    };
    PublishFormInput: {
      /** Format: int64 */
      expected_revision: number;
    };
    PublishTemplateInput: {
      expected_manifest_fingerprint?: string | null;
      /** Format: int64 */
      expected_revision: number;
      refresh_pins?: boolean;
    };
    /** @description The caller-owned draft body is never logged or persisted by this operation. */
    RenameGraphNodeInput: {
      body: unknown;
      next_id: string;
      node_id: string;
    };
    RenameGraphNodeOutput: {
      body: unknown;
    };
    /**
     * @description The acting principal on a request, joined for the card — the same
     *     subject/display-name shape `audit::AuditActor` uses.
     */
    RequestActor: {
      display_name: string;
      subject: string;
    };
    ResourceAttributeExpectation:
      | {
          /** @enum {string} */
          kind: 'present';
          value: unknown;
        }
      | {
          /** @enum {string} */
          kind: 'absent';
        };
    ResourceAttributeSpec: {
      mutable: boolean;
      mutation_class: Components['schemas']['ResourceMutationClass'];
      name: string;
      nullable: boolean;
      title: string;
      value_type: Components['schemas']['ResourceValueType'];
      visibility: Components['schemas']['ResourceVisibility'];
    };
    ResourceCollectionRef: {
      resource_type: string;
      /** Format: uuid */
      source_id: string;
    };
    ResourceContextAcceptance: {
      provider_kind: string;
      resource_type: string;
    };
    ResourceContextBindings: {
      external_id: string;
      resource_type: string;
      source_id: string;
    };
    /** @description Destination container of a move: an immutable parent identity plus the new local name. */
    ResourceDestination: {
      name: string;
      parent: Components['schemas']['ResourceRef'];
    };
    /** @enum {string} */
    ResourceDestinationEffect: 'none' | 'operational_metadata';
    /** @enum {string} */
    ResourceDestinationMode: 'none' | 'required';
    /** @enum {string} */
    ResourceEffect: 'read' | 'write' | 'create' | 'access' | 'destructive';
    /** @enum {string} */
    ResourceErrorCode:
      | 'unsupported'
      | 'invalid_request'
      | 'invalid_cursor'
      | 'not_found'
      | 'permission_denied'
      | 'conflict'
      | 'invalid_secret'
      | 'unavailable'
      | 'timeout'
      | 'invalid_provider_response'
      | 'identity_mismatch'
      | 'effect_unknown';
    ResourceFreshness: {
      /** Format: date-time */
      expires_at: string | null;
      /** Format: date-time */
      observed_at: string;
      origin: Components['schemas']['ResourceOrigin'];
    };
    ResourceGrantSelector: {
      container_type: string;
      operation: string;
      /** Format: uuid */
      principal_id: string;
      resource_type: string;
      scope: Components['schemas']['GrantScope'];
      target: Components['schemas']['GrantTarget'];
    };
    /** @enum {string} */
    ResourceGuarantee:
      | 'backend_atomic'
      | 'observed_write'
      | 'observed_precondition'
      | 'create'
      | 'read_only'
      | 'access_owner';
    /** @enum {string} */
    ResourceIdempotency: 'safe' | 'provider_key' | 'unsafe';
    ResourceInitialAccountState: {
      enabled: boolean;
    };
    ResourceLaunchContract: {
      accepts: Components['schemas']['ResourceContextAcceptance'][];
      bindings: Components['schemas']['ResourceContextBindings'];
      plan_nodes: string[];
    };
    ResourceLaunchInput: {
      /** Format: uuid */
      observation_id: string;
      ref: Components['schemas']['ResourceRef'];
    };
    /** @enum {string} */
    ResourceManagedBy: 'resource' | 'access';
    /** @enum {string} */
    ResourceMutationClass: 'ordinary' | 'protected' | 'security';
    ResourceObject: {
      attributes: {
        [key: string]: unknown;
      };
      freshness: Components['schemas']['ResourceFreshness'];
      redacted_fields: string[];
      ref: Components['schemas']['ResourceRef'];
      supported_operations: string[];
      unavailable_fields: string[];
      version: string | null;
    };
    ResourceOperationGrant: {
      attributes: string[];
      container_type: string;
      external_ids: string[];
      operation: string;
      /** Format: uuid */
      principal_id: string;
      resource_type: string;
      scope: Components['schemas']['GrantScope'];
      target: Components['schemas']['GrantTarget'];
    };
    ResourceOperationRequest: {
      destination: Components['schemas']['ResourceDestination'] | null;
      operation: string;
      preconditions?: Components['schemas']['ResourcePreconditions'];
      required_guarantee: Components['schemas']['ResourceGuarantee'];
      target: Components['schemas']['ResourceTarget'];
      values?: {
        [key: string]: unknown;
      };
    };
    ResourceOperationResult: {
      changed_attributes: string[];
      resource: Components['schemas']['ResourceObject'] | null;
      status: Components['schemas']['ResourceOperationStatus'];
    };
    ResourceOperationSpec: {
      action: string;
      attributes: string[];
      destination: Components['schemas']['ResourceDestinationMode'];
      /** @description A provider assertion, serialized like every other capability default. */
      destination_effect: Components['schemas']['ResourceDestinationEffect'];
      effect: Components['schemas']['ResourceEffect'];
      expectation_attributes: string[];
      guarantee: Components['schemas']['ResourceGuarantee'];
      idempotency: Components['schemas']['ResourceIdempotency'];
      managed_by: Components['schemas']['ResourceManagedBy'];
      name: string;
      permission: string;
      secret_attributes: string[];
      security_attributes: string[];
      target: Components['schemas']['ResourceTargetKind'];
    };
    /** @enum {string} */
    ResourceOperationStatus: 'applied' | 'unchanged';
    /** @enum {string} */
    ResourceOrigin: 'live' | 'snapshot';
    ResourcePage: {
      freshness: Components['schemas']['ResourceFreshness'];
      items: Components['schemas']['ResourceObject'][];
      next_cursor: string | null;
    };
    ResourcePlan: {
      allowed_attributes: string[];
      changes: Components['schemas']['ResourcePlanChange'][];
      destination: Components['schemas']['ResourceDestination'] | null;
      guarantee: Components['schemas']['ResourceGuarantee'];
      initial_account_state?: Components['schemas']['ResourceInitialAccountState'] | null;
      limitations: Components['schemas']['ResourcePlanLimitation'][];
      preconditions: Components['schemas']['ResourcePreconditions'];
      serialization: Components['schemas']['ResourceSerialization'];
    };
    ResourcePlanChange: {
      after: unknown;
      attribute: string;
      before: unknown;
      redacted: boolean;
    };
    /** @enum {string} */
    ResourcePlanLimitation: 'external_writer_race' | 'destination_parent_metadata';
    ResourcePreconditions: {
      expectations?: {
        [key: string]: Components['schemas']['ResourceAttributeExpectation'];
      };
      version?: string | null;
    };
    ResourceProbeResult: {
      freshness: Components['schemas']['ResourceFreshness'];
      status: Components['schemas']['ResourceProbeStatus'];
    };
    /** @enum {string} */
    ResourceProbeStatus: 'ok';
    ResourceProviderSpec: {
      probe: boolean;
      types: Components['schemas']['ResourceTypeSpec'][];
      /** Format: int32 */
      version: number;
    };
    ResourceReadCapabilities: {
      get: boolean;
      list: boolean;
      search: boolean;
    };
    ResourceReadError: {
      code: Components['schemas']['ResourceErrorCode'];
    };
    ResourceReadRequest:
      | {
          cursor?: string | null;
          /** @enum {string} */
          kind: 'list';
          /** Format: int32 */
          limit?: number;
          query?: string | null;
          resource_type: string;
          /** Format: uuid */
          source_id: string;
        }
      | {
          /** @enum {string} */
          kind: 'get';
          ref: Components['schemas']['ResourceRef'];
        }
      | {
          /** @enum {string} */
          kind: 'probe';
          /** Format: uuid */
          source_id: string;
        };
    ResourceReadResult:
      | Components['schemas']['ResourcePage']
      | Components['schemas']['ResourceObject']
      | Components['schemas']['ResourceProbeResult'];
    /** @enum {string} */
    ResourceReadStatus: 'queued' | 'running' | 'succeeded' | 'failed';
    ResourceReadTicket: {
      error: Components['schemas']['ResourceReadError'] | null;
      /** Format: date-time */
      expires_at: string;
      /** Format: uuid */
      id: string;
      result: Components['schemas']['ResourceReadResult'] | null;
      status: Components['schemas']['ResourceReadStatus'];
    };
    ResourceRef: {
      external_id: string;
      resource_type: string;
      /** Format: uuid */
      source_id: string;
    };
    /** @enum {string} */
    ResourceSerialization: 'urm_object' | 'none';
    ResourceTarget:
      | {
          /** @enum {string} */
          kind: 'object';
          ref: Components['schemas']['ResourceRef'];
        }
      | {
          /** @enum {string} */
          kind: 'collection';
          ref: Components['schemas']['ResourceCollectionRef'];
        };
    /** @enum {string} */
    ResourceTargetKind: 'object' | 'collection';
    ResourceTypeSpec: {
      attributes: Components['schemas']['ResourceAttributeSpec'][];
      identity_attribute: string;
      name: string;
      operations: Components['schemas']['ResourceOperationSpec'][];
      read: Components['schemas']['ResourceReadCapabilities'];
      title: string;
    };
    /** @enum {string} */
    ResourceValueType:
      | 'string'
      | 'integer'
      | 'number'
      | 'boolean'
      | 'datetime'
      | 'string_list'
      | 'reference'
      | 'reference_list';
    /** @enum {string} */
    ResourceVisibility: 'public' | 'redacted' | 'secret';
    RetentionApplication: {
      /** Format: int32 */
      cleaned_runs: number;
      /** Format: int32 */
      failed_runs: number;
      /** Format: date-time */
      finished_at: string;
      /** Format: uuid */
      id: string;
      /** Format: int64 */
      policy_revision: number;
      /** Format: int32 */
      selected_runs: number;
      /** Format: date-time */
      started_at: string;
      status: Components['schemas']['RetentionStatus'];
    };
    RetentionHistory: {
      has_more: boolean;
      items: Components['schemas']['RetentionApplication'][];
    };
    RetentionPolicy: {
      batch_limit: number;
      enabled: boolean;
      /** Format: int64 */
      interval_seconds: number;
      /** Format: int32 */
      log_days: number | null;
      /** Format: int32 */
      output_days: number | null;
      /** Format: int32 */
      payload_days: number | null;
      /** Format: int64 */
      revision: number;
      /** Format: date-time */
      updated_at: string;
    };
    RetentionPolicyInput: {
      enabled: boolean;
      /** Format: int64 */
      expected_revision: number;
      /** Format: int32 */
      log_days: number | null;
      /** Format: int32 */
      output_days: number | null;
      /** Format: int32 */
      payload_days: number | null;
    };
    RetentionPreview: {
      /** Format: date-time */
      as_of: string;
      batch_limit: number;
      candidate_runs: number;
      has_more: boolean;
      log_runs: number;
      output_runs: number;
      payload_runs: number;
      /** Format: int64 */
      policy_revision: number;
    };
    /** @enum {string} */
    RetentionStatus: 'completed' | 'partial' | 'failed';
    /**
     * @description The body of `POST /api/people/{id}/retire`. The reason is optional free
     *     text, trimmed and length-bounded at the boundary.
     */
    RetirePersonInput: {
      reason?: string | null;
    };
    RetryBatchInput: {
      idempotency_key: string;
      items: Components['schemas']['RetryBatchItem'][];
      /** Format: int64 */
      revision: number;
    };
    RetryBatchItem: {
      /** Format: uuid */
      item_id: string;
      planning?: Components['schemas']['RetryPlanning'] | null;
      /** Format: uuid */
      replacement_operation_id?: string | null;
    };
    RetryPlanning: {
      /** Format: uuid */
      observation_id?: string | null;
      request: Components['schemas']['ResourceOperationRequest'];
    };
    /** @enum {string} */
    RevokeScope: 'grant' | 'person';
    /**
     * @description A role from the `role` table (`migrations/0001_init.sql`) with the
     *     permission names it is granted — the settings UI's source for role
     *     choices, so it never hardcodes the role catalogue client-side.
     */
    RoleSummary: {
      builtin: boolean;
      name: string;
      permissions: string[];
    };
    RumBatch: {
      /** @description 1..=20 events; the whole batch stays below [`MAX_BODY_BYTES`]. */
      events: Components['schemas']['RumEvent'][];
      /** @description Frontend release identity (`VITE_URM_RELEASE`); `dev` for local builds. */
      release: string;
      /** @description Random per-tab session id, 16 lowercase hex characters. */
      session: string;
    };
    RumEvent: {
      code?: string | null;
      /** Format: int32 */
      column?: number | null;
      /** @description Error class name only, never a message or stack. */
      error?: string | null;
      /** @description Eight lowercase hex characters, synchronous FNV-1a of the class/site. */
      fingerprint?: string | null;
      /** Format: int32 */
      line?: number | null;
      metric?: Components['schemas']['RumMetric'] | null;
      name: Components['schemas']['RumEventName'];
      /**
       * Format: int64
       * @description Client clock, epoch milliseconds.
       */
      occurred_at?: number | null;
      rating?: Components['schemas']['RumRating'] | null;
      /** @description Router template (`/people/$id`) or `/api/<resource>` for API failures. */
      route?: string | null;
      /** @description Resource basename only, never a URL or path. */
      source?: string | null;
      /**
       * Format: int32
       * @description HTTP status; `0` denotes a network failure with no response.
       */
      status?: number | null;
      /** @description W3C trace id of the API request this failure belongs to. */
      trace_id?: string | null;
      /** Format: double */
      value?: number | null;
    };
    /**
     * @description The product event taxonomy. Names are the wire contract; adding one is a
     *     product change, not a client detail.
     * @enum {string}
     */
    RumEventName: 'web_vital' | 'js_error' | 'api_failure' | 'navigation' | 'process_run_started';
    /** @enum {string} */
    RumMetric: 'lcp' | 'cls' | 'inp' | 'fcp' | 'ttfb';
    /** @enum {string} */
    RumRating: 'good' | 'needs_improvement' | 'poor';
    /**
     * @description One run and the ordered steps reported for it. The run is nested under
     *     `run` rather than flattened so `RunSummary` stays the single shape the list
     *     and the detail view share.
     */
    RunDetail: {
      run: Components['schemas']['RunSummary'];
      steps: Components['schemas']['RunStepSummary'][];
    };
    /**
     * @description Public, value-free metadata of the current published template's run form.
     *     The schema is the publication-time snapshot, never inferred from the graph.
     */
    RunForm: {
      resource_context?: Components['schemas']['ResourceLaunchContract'] | null;
      /** Format: int64 */
      revision: number;
      schema: unknown;
      state: string;
    };
    /** @description The graph accepted for this execution, independent of current authoring. */
    RunGraph: {
      body: unknown;
    };
    RunList: {
      items: Components['schemas']['RunSummary'][];
      /**
       * Format: int64
       * @description Counts every run matching the filters, ignoring `limit`/`offset` —
       *     the pagination denominator the SPA renders.
       */
      total: number;
    };
    RunStepAttemptSummary: {
      /** Format: int32 */
      attempt: number;
      detail: string | null;
      /** Format: date-time */
      finished_at: string | null;
      id: string;
      inputs: unknown;
      /** Format: int32 */
      max_attempts: number | null;
      outputs: unknown;
      /** Format: date-time */
      started_at: string;
      status: Components['schemas']['RunStepStatus'];
    };
    /**
     * @description One log line of one step attempt, ordered by `seq`. The worker wrote it;
     *     the API only stored and paginates it.
     */
    RunStepLogItem: {
      /** Format: date-time */
      at: string;
      level: string;
      message: string;
      provider?: string | null;
      /** Format: int32 */
      seq: number;
      /** @description `log`, `stdout` or `stderr`; captured streams always identify their tool. */
      stream: string;
      tool?: string | null;
    };
    /**
     * @description One page of a step's log for one attempt.
     *
     *     `next_after` is the seq of the last returned line on any non-empty page,
     *     whether or not more rows exist: a live follow reconnect resumes from the
     *     last line it saw even at the present end, so `has_more` says "more rows
     *     exist past this cursor now" rather than "the cursor is usable". An empty
     *     page carries the request's own `after` back — `null` when none was given —
     *     so a poller keeps its position. If both stream classes were cleaned, the
     *     page is empty and its cursor is `null`. `attempt` echoes the attempt this page
     *     describes; `has_more` comes from asking for one row more than `limit`.
     */
    RunStepLogPage: {
      /** Format: int32 */
      attempt: number;
      has_more: boolean;
      items: Components['schemas']['RunStepLogItem'][];
      /** Format: date-time */
      log_cleaned_at: string | null;
      /** Format: int32 */
      next_after: number | null;
      /** Format: date-time */
      output_cleaned_at: string | null;
    };
    /** @enum {string} */
    RunStepPhase: 'execution' | 'compensation';
    /** @enum {string} */
    RunStepStatus: 'running' | 'succeeded' | 'failed' | 'planned';
    /** @description UUID-addressed step; latest metadata is derived from its recorded attempts. */
    RunStepSummary: {
      /** Format: int32 */
      attempt: number;
      attempts: Components['schemas']['RunStepAttemptSummary'][];
      detail: string | null;
      /** Format: date-time */
      finished_at: string | null;
      /**
       * @description Durable form wait for this step's latest recorded attempt. Its protected
       *     schema and answer are available only through the form endpoint.
       */
      form_wait_id: string | null;
      id: string;
      /**
       * @description The resolved action inputs the worker reported for this step, `null`
       *     when it reported none. Already secret-free when it arrived; the API
       *     stores and serves it verbatim.
       */
      inputs: unknown;
      /** Format: int32 */
      max_attempts: number | null;
      name: string;
      node_id: string;
      /**
       * @description The sanitized action outputs the worker reported for this step, `null`
       *     when it reported none.
       */
      outputs: unknown;
      phase: Components['schemas']['RunStepPhase'];
      /** Format: date-time */
      started_at: string;
      status: Components['schemas']['RunStepStatus'];
    };
    /**
     * @description One reported run. `source_id`/`source_name`/`finished_at`/`error` and the
     *     two cancellation columns are always present on the wire and `null` when
     *     they do not apply — a reader must be able to tell "no source" or "nobody
     *     asked to cancel" apart from a forgotten join.
     */
    RunSummary: {
      /**
       * Format: date-time
       * @description When a cancellation was requested from the portal, `null` if never.
       */
      cancel_requested_at?: string | null;
      cancel_requested_by: Components['schemas']['CancelRequestedBy'] | null;
      error?: string | null;
      /** Format: date-time */
      finished_at?: string | null;
      id: string;
      /**
       * @description `true` for a dry run the API planned without touching a provider,
       *     `false` for every worker-executed run.
       */
      is_dry_run: boolean;
      /** Format: date-time */
      payload_cleaned_at: string | null;
      payload_cleanup_available: boolean;
      payload_cleanup_unavailable_reason:
        Components['schemas']['PayloadCleanupUnavailableReason'] | null;
      /**
       * @description The schedule that fired this run, `null` when it was started by hand or
       *     was not a template run. Lets the list mark a scheduled run.
       */
      schedule_id?: string | null;
      source_id?: string | null;
      source_name?: string | null;
      /** Format: date-time */
      started_at: string;
      status: string;
      /** @description The template this run executed, `null` when it was not a template run. */
      template_name?: string | null;
      /**
       * Format: int64
       * @description The accepted template revision this run executed, `null` when it was
       *     not a template run.
       */
      template_revision?: number | null;
      /** @description Immutable accepted snapshot identity, absent only for non-template runs. */
      template_run_request_id?: string | null;
      temporal_run_id: string;
      temporal_workflow_id: string;
      workflow_type: string;
    };
    RunToolArtifact:
      | {
          /** Format: int32 */
          bytes: number;
          name: string;
          /** Format: int32 */
          ordinal: number;
          sha256: string;
          /** @enum {string} */
          state: 'captured';
        }
      | {
          name: string;
          /** Format: int32 */
          ordinal: number;
          reason: Components['schemas']['ArtifactUnavailableReason'];
          /** @enum {string} */
          state: 'unavailable';
        };
    /**
     * @description Страница результатов одной попытки одного шага. `cleaned_at` — метка очистки
     *     попытки (`null`, если её не очищали): сама метка, без содержимого.
     */
    RunToolResultPage: {
      /** Format: int32 */
      attempt: number;
      /** Format: date-time */
      cleaned_at?: string | null;
      items: Components['schemas']['RunToolResultSummary'][];
      run_id: string;
      step_id: string;
    };
    /**
     * @description Сводка одного результата: все поля входа, кроме самих потоков, вместо них —
     *     число сохранённых байт UTF-8. Файлы представлены только метаданными.
     */
    RunToolResultSummary: {
      artifacts: Components['schemas']['RunToolArtifact'][];
      capture_errors: string[];
      /** Format: int32 */
      exit_code?: number | null;
      /** Format: date-time */
      finished_at: string;
      /** Format: int32 */
      invocation: number;
      outcome: Components['schemas']['ToolOutcome'];
      provider?: string | null;
      redaction_gap: boolean;
      /** Format: date-time */
      started_at: string;
      /** Format: int32 */
      stderr_bytes: number;
      stderr_line_split: boolean;
      stderr_truncated: boolean;
      /** Format: int32 */
      stdout_bytes: number;
      stdout_line_split: boolean;
      stdout_truncated: boolean;
      tool: string;
    };
    /** @description The latest run with this schedule, derived from `run.schedule_id`. */
    ScheduleLastRun: {
      id: string;
      started_at: string;
      status: string;
    };
    SecretSummary: {
      /** Format: date-time */
      created_at: string;
      /** Format: int32 */
      key_version: number;
      name: string;
    };
    SourceGroupList: {
      items: Components['schemas']['SourceGroupSummary'][];
      /** Format: int64 */
      limit: number;
      /** Format: int64 */
      offset: number;
      /** Format: int64 */
      total: number;
    };
    SourceGroupSummary: {
      display_name: string;
      external_id: string;
      id: string;
      locator_dn: string | null;
      /**
       * @description Whether URM may manage this group's membership. Server-confirmed, not a
       *     UI guess: the source must allow membership writes AND the group's
       *     observed model must be the writable DN form. A POSIX/mixed/unknown group
       *     is `false` even on a source that allows writes.
       */
      management_available: boolean;
      /**
       * @description Why membership management is unavailable, or `null` when it is. Always
       *     present on the wire so a reader can tell "no reason" from a forgotten
       *     field.
       */
      management_unavailable_reason: string | null;
      /** Format: int64 */
      members_count: number;
      source_id: string;
      source_name: string;
    };
    SourceInput: {
      /**
       * @description Absent in the request body defaults to `{}` ([`default_config`]) —
       *     not a required field on the wire.
       */
      config?: unknown;
      kind: string;
      name: string;
      /** @description Absent in the request body defaults to `false` — approval is opt-in. */
      requires_person_approval?: boolean;
    };
    SourceSummary: {
      /** @description Server-confirmed capability, not a UI guess from `kind` or `config`. */
      can_create_person: boolean;
      config: unknown;
      /** Format: date-time */
      created_at: string;
      /** @description Stable source identifier used by person and run filters. */
      id: string;
      kind: string;
      name: string;
      /**
       * @description When true, a create for this source waits for a `people.approve`
       *     holder's decision instead of going straight to the source
       *     (`migrations/0001_init.sql`).
       */
      requires_person_approval: boolean;
      /**
       * Format: date-time
       * @description The pending on-demand sync request, or `null` when none is pending —
       *     always present on the wire so a reader can tell "no request" from a
       *     forgotten field.
       */
      sync_requested_at: string | null;
      /** Format: date-time */
      updated_at: string;
    };
    /** @description `POST /api/sources/{name}/sync` response: when the request was recorded. */
    SourceSyncRequest: {
      /** Format: date-time */
      sync_requested_at: string;
    };
    /**
     * @description `POST /api/runs` request body: the template name and the run variables.
     *     `variables` is optional and defaults to `{}`.
     */
    StartRunInput: {
      /** Format: int64 */
      expected_revision: number;
      resource_context?: Components['schemas']['ResourceLaunchInput'] | null;
      template: string;
      variables?: {
        [key: string]: FormAnswerValue;
      };
    };
    SubmitInput: {
      /** Format: int64 */
      revision: number;
      /** Format: uuid */
      submission_id: string;
      values: {
        [key: string]: FormAnswerValue;
      };
    };
    /** @description Public bootstrap payload returned by `GET /api/telemetry/config`. */
    TelemetryConfig: {
      enabled: boolean;
    };
    /** @description Current definition and nullable publication pins. */
    TemplateDetail: {
      body: unknown;
      category: string;
      /** Format: date-time */
      created_at: string;
      execution_manifest?: unknown;
      name: string;
      published: boolean;
      /** Format: int64 */
      revision: number;
      /** Format: date-time */
      updated_at: string;
    };
    TemplateList: {
      items: Components['schemas']['TemplateSummary'][];
      /** Format: int64 */
      limit: number;
      /** Format: int64 */
      offset: number;
      /**
       * Format: int64
       * @description Counts every template, ignoring `limit`/`offset` — the pagination
       *     denominator the SPA renders.
       */
      total: number;
    };
    /**
     * @description `POST /api/templates/{name}/run` and `POST /api/templates/{name}/dry-run`
     *     request body. `variables` is optional and defaults to `{}`.
     */
    TemplateRunInput: {
      /**
       * Format: int64
       * @description Form-consuming clients send the revision returned by run-form. A stale
       *     form must never launch a newer graph, even if its schema is unchanged.
       */
      expected_revision: number;
      resource_context?: Components['schemas']['ResourceLaunchInput'] | null;
      variables?: {
        [key: string]: FormAnswerValue;
      };
    };
    /**
     * @description A queued (or dry-run audit) request to run a template — the `202` response
     *     of `POST /api/templates/{name}/run` and `POST /api/runs`. `id` names the
     *     `template_run_request` row, not the `run` row: the run id exists only after
     *     the worker reports the execution.
     */
    TemplateRunRequest: {
      /** Format: date-time */
      created_at: string;
      dry_run: boolean;
      /**
       * @description The frozen manifest copied into the request — the pins the worker will
       *     execute, never a freshly computed set.
       */
      execution_manifest: unknown;
      id: string;
      status: string;
      template_name: string;
      /** Format: int64 */
      template_revision: number;
    };
    /**
     * @description One schedule. Timestamps are RFC 3339 text; `created_by` is the creator
     *     principal's subject, retained by the ownership FK; `last_run` is the latest
     *     run with this schedule, null when it never ran.
     */
    TemplateSchedule: {
      created_at: string;
      created_by: string;
      enabled: boolean;
      /** Format: int32 */
      every_seconds: number;
      id: string;
      last_run?: Components['schemas']['ScheduleLastRun'] | null;
      template_name: string;
      updated_at: string;
      variables: {
        [key: string]: FormAnswerValue;
      };
    };
    TemplateScheduleList: {
      items: Components['schemas']['TemplateSchedule'][];
    };
    /** @description Current definition metadata. */
    TemplateSummary: {
      /** @description Process category: access, lifecycle, accounts, integrations, custom. */
      category: string;
      /** @description Human-readable inline launch form title, or the template name. */
      display_title: string;
      /** @description The shipped catalog owns this name, including adopted templates. */
      is_system: boolean;
      name: string;
      published: boolean;
      resource_context?: Components['schemas']['ResourceLaunchContract'] | null;
      /** Format: int64 */
      revision: number;
      /** Format: date-time */
      updated_at: string;
    };
    /**
     * @description Исход запуска инструмента как публичное перечисление: SDK выводит
     *     типизированный дискриминатор, а не произвольную строку. Значения провода —
     *     те же, что в `OUTCOMES` и в check-ограничении миграции.
     * @enum {string}
     */
    ToolOutcome: 'completed' | 'timed_out' | 'canceled' | 'launch_failed';
    UpdateFormInput: {
      /** Format: int64 */
      expected_revision: number;
      schema: unknown;
    };
    UpdateRolePermissionsInput: {
      /**
       * @description Non-empty subset of the caller's live permissions plus the role's
       *     current permissions.
       */
      permissions: string[];
    };
    UpdateTemplateInput: {
      body: unknown;
      /** Format: int64 */
      expected_revision: number;
    };
    /**
     * @description `PATCH /api/templates/{name}/schedules/{id}` request body. `enabled` is the
     *     only mutable field: changing the cadence or variables is a new schedule.
     */
    UpdateTemplateScheduleInput: {
      enabled: boolean;
    };
    /** @enum {string} */
    WaitAction: 'approve' | 'reject' | 'resume' | 'skip';
    /** @enum {string} */
    WaitStatus: 'waiting' | 'decided' | 'completed' | 'canceled' | 'expired';
  };
  responses: never;
  parameters: never;
  requestBodies: never;
  headers: never;
  pathItems: never;
}
interface Operations {
  list_access_inventory: {
    parameters: {
      query?: {
        /** @description Column filters as a JSON object keyed by the table's column ids (`access`, `person`, `account`, `source`, `term`, `observed`, `granted`, `revoked`, `status`) with optional `text`, `values`, `from` and `to` members. Date bounds are inclusive UTC calendar days and filter current inventory rows, not historical snapshots; ANDed with `q`/`view`/`person_id`/`source_id` and applied to `total` as well as the page; at most 8192 bytes. `status` selections are the rendered pill: `write_in_flight`, `added`, `recorded`, `write_failed`, `writing`, `unknown`, `removed`, `nothing_to_remove`, `removal_failed`, `awaiting_removal`, `account_absent`, `observation_unknown`, `unverified`, `present`, `absent` */
        filters?: string;
        /** @description Defaults to 50; the server clamps all values to 1..=100 */
        limit?: number;
        /** @description Defaults to 0; negative values become 0; values above 10000 are rejected with 400 */
        offset?: number;
        /** @description Restrict to one person's UUID */
        person_id?: string;
        /** @description Substring match on person/account/source/group */
        q?: string;
        /** @description Restrict to one source's UUID */
        source_id?: string;
        /** @description all (default) | approaching | attention | history */
        view?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['AccessInventoryPage'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  check: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['AccessEligibilityInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['AccessEligibility'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  list_actions: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ActionSummary'][];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_audit_events: {
    parameters: {
      query?: {
        /** @description Exact match on the event action */
        action?: string;
        /** @description Matches the actor's subject or display name by substring; `%` and `_` are matched literally */
        actor?: string;
        /** @description Column filters as a JSON object keyed by the table's column ids (`time`, `event`, `object`, `actor`) with optional `text`, `values`, `from` and `to` members; ANDed with `action`/`actor` and applied to `total` as well as the page */
        filters?: string;
        /** @description Defaults to 50; the server clamps all values to 1..=200 */
        limit?: number;
        /** @description Defaults to 0; negative values become 0; values above 10000 are rejected with 400 */
        offset?: number;
        /** @description Exact person UUID: returns that person's `person.*` events by exact target, grant audit events whose exact target is an `access_grant` owned by the person, and run events whose `run_id` is proven through `access_process_command.grant_ids` without another person's grant in the run. Requires `people.read` and `access.read`; `runs.read` gates run events and run links. Proven links are returned as optional `grant_id` and `run_id` fields */
        person_id?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['AuditEventList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  export_audit_events: {
    parameters: {
      query?: {
        /** @description Exact match on the event action */
        action?: string;
        /** @description Matches the actor's subject or display name by substring */
        actor?: string;
        /** @description The same column-filter JSON as /api/audit/events; ANDed with action/actor before the export limit */
        filters?: string;
        /** @description Export format: 'json' (default) or 'csv' */
        format?: string;
        /** @description Maximum events to export (up to 10000, default 10000) */
        limit?: number;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description Exported audit events */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['AuditEventList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  callback: {
    parameters: {
      query?: {
        code?: string;
        error?: string;
        error_description?: string;
        state?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description Redirect to `/` (authenticated) or `/?auth=denied` (no group_role_mapping row matches) */
      303: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Bad Gateway */
      502: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Service Unavailable */
      503: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  challenge: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['CsrfChallenge'];
        };
      };
      /** @description Too Many Requests */
      429: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  local_login: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['LocalLogin'];
      };
    };
    responses: {
      /** @description No Content */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Too Many Requests */
      429: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Service Unavailable */
      503: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  login: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description Redirect to OIDC provider */
      303: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Login rate limit exceeded */
      429: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Service Unavailable */
      503: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  logout: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['CsrfChallenge'];
      };
    };
    responses: {
      /** @description Session deleted */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  me: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['Profile'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  methods: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['AuthMethods'];
        };
      };
    };
  };
  get_branding: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['Branding'];
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
    };
  };
  get_branding_asset: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        /** @description logo or favicon */
        asset: string;
        version: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'image/png': string;
          'image/svg+xml': string;
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
    };
  };
  list_forms: {
    parameters: {
      query?: {
        /** @description Column filters as a JSON object keyed by the table's column ids (`title`, `name`, `state`, `changed`) with optional `text`, `values`, `from` and `to` members; applied to `total` as well as the page */
        filters?: string;
        limit?: number;
        offset?: number;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['FormList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['FormViolations'];
        };
      };
    };
  };
  create_form: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['CreateFormInput'];
      };
    };
    responses: {
      /** @description Created */
      201: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['FormDetail'];
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['FormViolations'];
        };
      };
    };
  };
  get_form: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['FormDetail'];
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
    };
  };
  update_form: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['UpdateFormInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['FormDetail'];
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['FormViolations'];
        };
      };
    };
  };
  delete_form: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description No Content */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
    };
  };
  publish_form: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['PublishFormInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['FormDetail'];
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
    };
  };
  list_notifications: {
    parameters: {
      query?: {
        /** @description Defaults to 50; clamped to 1..=100 */
        limit?: number;
        /** @description Non-negative pagination offset */
        offset?: number;
        /** @description Return only unread notifications (default false) */
        unread_only?: boolean;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['NotificationList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  mark_notification_read: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        /** @description Notification id */
        id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['NotificationItem'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_notification_recipients: {
    parameters: {
      query?: {
        /** @description Comma-separated principal UUIDs to hydrate exactly; mutually exclusive with search */
        ids?: string;
        /** @description Defaults to 50; clamped to 1..=100 */
        limit?: number;
        /** @description Case-insensitive filter over display name or subject */
        search?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['NotificationRecipientList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_people: {
    parameters: {
      query?: {
        /** @description Column filters as a JSON object keyed by the table's column ids (`name`, `login`, `email`, `source`, `status`) with optional `text`, `values`, `from` and `to` members; `source` matches the source name the cell shows, `status` the status pill; ANDed with the global parameters and applied to `total` as well as the page */
        filters?: string;
        /** @description Defaults to 20; the server clamps all values to 1..=100 */
        limit?: number;
        /** @description Defaults to 0; negative values become 0; values above 10000 are rejected with 400 */
        offset?: number;
        /** @description Trimmed; must be 2..=100 characters; `%` and `_` are matched literally */
        q?: string;
        source_id?: string;
        /** @description Filter by status: 'active', 'disabled', or 'retired' */
        status?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['PeopleList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  create_person_request: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['CreatePersonRequestInput'];
      };
    };
    responses: {
      /** @description Accepted */
      202: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['PersonCreateRequest'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  get_person: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['PersonDetail'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_access_grants: {
    parameters: {
      query?: {
        /** @description Defaults to 50; the server clamps all values to 1..=100 */
        limit?: number;
        /** @description Defaults to 0; negative values become 0; values above 10000 are rejected with 400 */
        offset?: number;
      };
      header?: never;
      path: {
        id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['AccessGrantList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_grant_notices: {
    parameters: {
      query?: {
        /** @description Last identity id from the previous page; at most 2000 outcomes per page, current window first */
        after?: string;
      };
      header?: never;
      path: {
        grant_id: string;
        id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['GrantNoticeDeliveryPage'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
    };
  };
  retire_person: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['RetirePersonInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['PersonRetirement'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_person_requests: {
    parameters: {
      query?: {
        /** @description Column filters as a JSON object keyed by the table's column ids (`person`, `login`, `source`, `requester`, `date`, `status`) with optional `text`, `values`, `from` and `to` members; `source` matches the source name the cell shows; ANDed with the author scope and `state`, and applied to `total` as well as the page */
        filters?: string;
        /** @description Defaults to 20; the server clamps all values to 1..=100 */
        limit?: number;
        /** @description Defaults to 0; negative values become 0; values above 10000 are rejected with 400 */
        offset?: number;
        /** @description One of `pending_approval`, `approved`, `created`, `rejected`, `failed` */
        state?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['PersonRequestList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  get_person_request: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['PersonRequest'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  approve_person_request: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['PersonRequestDecisionInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['PersonRequest'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  reject_person_request: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['PersonRequestDecisionInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['PersonRequest'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_providers: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ProviderSummary'][];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_access_grant_report: {
    parameters: {
      query?: {
        /** @description Defaults to 50; clamped to 1..=100 */
        limit?: number;
        /** @description Pagination offset */
        offset?: number;
        /** @description Filter by source UUID */
        source_id?: string;
        /** @description Filter by state: approaching, overdue or expired_revoked */
        state?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['AccessGrantReportList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_dead_accounts: {
    parameters: {
      query?: {
        /** @description Minimum inactive days (default 90) */
        days?: number;
        /** @description JSON column filters: account text, lastLogin date range, state selections; at most 8192 bytes */
        filters?: string;
        /** @description Defaults to 50; clamped to 1..=100 */
        limit?: number;
        /** @description Include accounts with no login record (default true) */
        never_logged_in?: boolean;
        /** @description Pagination offset */
        offset?: number;
        /** @description Filter by source UUID */
        source_id?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['DeadAccountList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_runs: {
    parameters: {
      query?: {
        /** @description Column filters as a JSON object keyed by the table's column ids (`process`, `status`, `started`, `duration`, `mode`) with optional `text`, `values`, `from` and `to` members; `process` matches the template or source name shown in the cell, while process type uses the separate `workflow_type` parameter; `duration` matches the elapsed seconds it formats; ANDed with the global parameters and applied to `total` as well as the page */
        filters?: string;
        /** @description Defaults to 50; the server clamps all values to 1..=200 */
        limit?: number;
        /** @description Defaults to 0; negative values become 0; values above 10000 are rejected with 400 */
        offset?: number;
        /** @description UUID of the source the run belongs to */
        source_id?: string;
        /** @description One of running, succeeded, failed, canceled */
        status?: string;
        /** @description Exact name of the template the run executed */
        template_name?: string;
        /** @description Exact Temporal run ID */
        temporal_run_id?: string;
        /** @description Exact match on the workflow type */
        workflow_type?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RunList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  start_run: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['StartRunInput'];
      };
    };
    responses: {
      /** @description Accepted */
      202: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['TemplateRunRequest'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  get_run: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        /** @description UUID of the run */
        id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RunDetail'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  cancel_run: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        /** @description UUID of the run */
        id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RunSummary'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  delete_run_data: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['DeleteRunDataInput'];
      };
    };
    responses: {
      /** @description No Content */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
    };
  };
  list_decisions: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        /** @description UUID of the run */
        id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['DecisionWaitList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Gone */
      410: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  decide: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        /** @description UUID of the run */
        id: string;
        /** @description UUID of the decision wait */
        wait_id: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['DecisionInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['DecisionWaitItem'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Gone */
      410: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  run_events: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        /** @description UUID of the run */
        id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/event-stream': string;
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  get_run_form_wait: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
        wait_id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['FormWait'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Gone */
      410: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  submit_form: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
        wait_id: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['SubmitInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['FormWait'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Gone */
      410: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  get_run_graph: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        /** @description UUID of the run */
        id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RunGraph'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Gone */
      410: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  get_run_step_logs: {
    parameters: {
      query?: {
        /** @description Return lines with seq greater than this; omitted starts at the first line and an empty page echoes it back as next_after */
        after?: number;
        /** @description Retry of the step to read; omitted follows the step's current attempt */
        attempt?: number;
        /** @description Defaults to 200; values outside 1..=500 are rejected with 400 */
        limit?: number;
      };
      header?: never;
      path: {
        /** @description UUID of the run */
        id: string;
        /** @description UUID of the step within the run */
        step_id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RunStepLogPage'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_run_tool_results: {
    parameters: {
      query: {
        /** @description Retry of the step to read; required and positive */
        attempt: number;
      };
      header?: never;
      path: {
        /** @description UUID of the run */
        id: string;
        /** @description UUID of the step within the run */
        step_id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RunToolResultPage'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  delete_run_tool_results: {
    parameters: {
      query: {
        /** @description Retry of the step to clean; required and positive */
        attempt: number;
      };
      header?: never;
      path: {
        /** @description UUID of the run */
        id: string;
        /** @description UUID of the step within the run */
        step_id: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['DeleteRunToolResultsInput'];
      };
    };
    responses: {
      /** @description The attempt's tool results are cleaned */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  download_run_tool_artifact: {
    parameters: {
      query: {
        /** @description Required attempt */
        attempt: number;
      };
      header?: never;
      path: {
        /** @description Run UUID */
        id: string;
        invocation: number;
        ordinal: number;
        /** @description Step UUID within the run */
        step_id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/octet-stream': string;
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Artifact unavailable */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Gone */
      410: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
    };
  };
  download_run_tool_output: {
    parameters: {
      query: {
        /** @description Retry of the step to read; required and positive */
        attempt: number;
        /** @description Which captured stream: stdout or stderr */
        stream: string;
      };
      header?: never;
      path: {
        /** @description UUID of the run */
        id: string;
        /** @description Ordinal of the tool invocation */
        invocation: number;
        /** @description UUID of the step within the run */
        step_id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Gone */
      410: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_secrets: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['SecretSummary'][];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  create_secret: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['CreateSecretInput'];
      };
    };
    responses: {
      /** @description Created */
      201: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['SecretSummary'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  delete_secret: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description Secret deleted */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  put_branding: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['BrandingInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['Branding'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Too Many Requests */
      429: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  reset_branding: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['Branding'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  get_group_role_mappings: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['GroupRoleMapping'][];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  put_group_role_mappings: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['GroupRoleMapping'][];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['GroupRoleMapping'][];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  get_install_vars: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['InstallConfiguration'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  put_install_vars: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['InstallConfiguration'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['InstallConfiguration'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_principals: {
    parameters: {
      query?: {
        /** @description Comma-separated principal UUIDs to hydrate exactly; mutually exclusive with search */
        ids?: string;
        /** @description Defaults to 50; clamped to 1..=100 */
        limit?: number;
        /** @description Case-insensitive filter over display name or subject */
        search?: string;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['NotificationRecipientList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  get_policy: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RetentionPolicy'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  put_policy: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['RetentionPolicyInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RetentionPolicy'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  history: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RetentionHistory'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  preview: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['RetentionPolicyInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RetentionPreview'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  list_roles: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RoleSummary'][];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  create_role: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['CreateRoleInput'];
      };
    };
    responses: {
      /** @description Created */
      201: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RoleSummary'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  update_role: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        /** @description Role name */
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['UpdateRolePermissionsInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RoleSummary'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  delete_role: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        /** @description Role name */
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description Role deleted */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_sources: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['SourceSummary'][];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  create_source: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['SourceInput'];
      };
    };
    responses: {
      /** @description Created */
      201: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['SourceSummary'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  get_source: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['SourceSummary'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  update_source: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['SourceInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['SourceSummary'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  delete_source: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description Source deleted */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Source is referenced by a person, grant notice policy, or payload-cleaned run */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_source_groups: {
    parameters: {
      query?: {
        limit?: number;
        /** @description When true, return only ready managed Keycloak groups of this source */
        managed_only?: boolean;
        offset?: number;
        q?: string;
      };
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['SourceGroupList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  create: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['CreateBatchInput'];
      };
    };
    responses: {
      /** @description Created */
      201: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['BatchTicket'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  get_resource_batch: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['BatchTicket'];
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  confirm: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['BatchRoundAction'];
      };
    };
    responses: {
      /** @description Accepted */
      202: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['BatchTicket'];
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  retry: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['RetryBatchInput'];
      };
    };
    responses: {
      /** @description Created */
      201: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['BatchTicket'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  stop: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['BatchRoundAction'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['BatchTicket'];
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  grants: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceOperationGrant'][];
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  put_grant: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['ResourceOperationGrant'];
      };
    };
    responses: {
      /** @description No Content */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  delete_grant: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['ResourceGrantSelector'];
      };
    };
    responses: {
      /** @description No Content */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  plan: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['PlanInput'];
      };
    };
    responses: {
      /** @description Created */
      201: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['OperationTicket'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceReadError'];
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceReadError'];
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceReadError'];
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceReadError'];
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceReadError'];
        };
      };
      /** @description Service Unavailable */
      503: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceReadError'];
        };
      };
    };
  };
  get_resource_operation: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['OperationTicket'];
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  execute: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description Accepted */
      202: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['OperationTicket'];
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceReadError'];
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceReadError'];
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceReadError'];
        };
      };
      /** @description Service Unavailable */
      503: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceReadError'];
        };
      };
    };
  };
  submit: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['ResourceReadRequest'];
      };
    };
    responses: {
      /** @description Accepted */
      202: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceReadTicket'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  get_ticket: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ResourceReadTicket'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  request_source_sync: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description Accepted */
      202: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['SourceSyncRequest'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_group_sources: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['GroupSourceChoice'][];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  telemetry_config: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description Browser telemetry configuration */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['TelemetryConfig'];
        };
      };
    };
  };
  ingest_rum: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['RumBatch'];
      };
    };
    responses: {
      /** @description Batch accepted */
      202: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Invalid batch */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Telemetry disabled */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Peer rate limit exceeded */
      429: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_templates: {
    parameters: {
      query?: {
        /** @description Defaults to 20; the server clamps all values to 1..=100 */
        limit?: number;
        /** @description Defaults to 0; negative values become 0; values above 10000 are rejected with 400 */
        offset?: number;
        /** @description Lists only published definitions; mandatory for callers without templates.publish */
        published_only?: boolean;
      };
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['TemplateList'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['GraphViolations'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  create_template: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['CreateTemplateInput'];
      };
    };
    responses: {
      /** @description Created */
      201: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['TemplateSummary'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['GraphViolations'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['GraphViolations'];
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  get_template: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['TemplateDetail'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  update_template: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['UpdateTemplateInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['TemplateDetail'];
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['GraphViolations'];
        };
      };
    };
  };
  delete_template: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description No Content */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
    };
  };
  dry_run_template: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['TemplateRunInput'];
      };
    };
    responses: {
      /** @description Accepted */
      202: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RunDetail'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  preflight_template: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['TemplateRunInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['PreflightResult'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  publish_template: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['PublishTemplateInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['TemplateDetail'];
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['GraphViolations'];
        };
      };
    };
  };
  preview_publication: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['PreviewPublicationInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['PreviewPublicationOutput'];
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['GraphViolations'];
        };
      };
    };
  };
  run_template: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['TemplateRunInput'];
      };
    };
    responses: {
      /** @description Accepted */
      202: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['TemplateRunRequest'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  get_run_form: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RunForm'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_template_schedules: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['TemplateScheduleList'];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  create_template_schedule: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['CreateTemplateScheduleInput'];
      };
    };
    responses: {
      /** @description Created */
      201: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['TemplateSchedule'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Conflict */
      409: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  delete_template_schedule: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
        name: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description Schedule deleted */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  update_template_schedule: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        id: string;
        name: string;
      };
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['UpdateTemplateScheduleInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['TemplateSchedule'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unprocessable Entity */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  rename_graph_node: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['RenameGraphNodeInput'];
      };
    };
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['RenameGraphNodeOutput'];
        };
      };
      /** @description Invalid rename operation (JSON) or malformed JSON extraction (text) */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['GraphViolations'];
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Payload Too Large */
      413: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsupported Media Type */
      415: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unsafe expression (JSON) or invalid request field extraction (text) */
      422: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['GraphViolations'];
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  list_tokens: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description OK */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['ApiTokenSummary'][];
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  create_token: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody: {
      content: {
        'application/json': Components['schemas']['CreateTokenInput'];
      };
    };
    responses: {
      /** @description Created */
      201: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'application/json': Components['schemas']['CreatedApiToken'];
        };
      };
      /** @description Bad Request */
      400: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  revoke_token: {
    parameters: {
      query?: never;
      header?: never;
      path: {
        /** @description Token identifier */
        id: string;
      };
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description Token revoked */
      204: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Unauthorized */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Forbidden */
      403: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Not Found */
      404: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
      /** @description Internal Server Error */
      500: {
        headers: {
          [name: string]: unknown;
        };
        content: {
          'text/plain; charset=utf-8': string;
        };
      };
    };
  };
  method_not_allowed: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description Only POST is accepted; the response carries `Allow: POST` */
      405: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
  rpc: {
    parameters: {
      query?: never;
      header?: never;
      path?: never;
      cookie?: never;
    };
    requestBody?: never;
    responses: {
      /** @description JSON-RPC response envelope; transport errors use 401 */
      200: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Notification accepted */
      202: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
      /** @description Missing or unusable Bearer API token */
      401: {
        headers: {
          [name: string]: unknown;
        };
        content?: never;
      };
    };
  };
}
