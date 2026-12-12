const { randomUUID } = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");
const { createRequire } = require("node:module");
const { spawn } = require("node:child_process");

const root = path.resolve(__dirname, "../..");
const webRequire = createRequire(path.join(root, "apps/web/package.json"));
const output = path.join(root, ".ci/e2e-session");
const contextBinding = Symbol.for("urm.e2e.session-diagnostic-context");
const observedPaths = new Set([
  "/api/auth/login",
  "/api/auth/callback",
  "/api/auth/me",
  "/api/auth/logout",
]);

function target(env) {
  try {
    const db = new URL(env.URM_API_DATABASE_URL);
    const api = new URL(env.E2E_BASE_URL);
    const kc = new URL(env.HARNESS_KEYCLOAK_URL);
    if (
      !["true", "1"].includes(env.CI) ||
      env.E2E_SESSION_DIAGNOSTICS !== "1" ||
      !["postgres:", "postgresql:"].includes(db.protocol) ||
      db.hostname !== "postgres" ||
      (db.port && db.port !== "5432") ||
      db.pathname !== "/urm" ||
      db.search ||
      db.hash ||
      api.protocol !== "http:" ||
      api.hostname !== "api" ||
      api.port !== "8080" ||
      kc.protocol !== "http:" ||
      kc.hostname !== "keycloak" ||
      kc.port !== "8080" ||
      [api, kc].some(
        (url) =>
          url.username ||
          url.password ||
          url.search ||
          url.hash ||
          url.pathname !== "/",
      )
    ) {
      throw new Error("diagnostic_target_refused");
    }
    return {
      connectionString: env.URM_API_DATABASE_URL,
      issuer: `${env.HARNESS_KEYCLOAK_URL}/realms/urm`,
      localEnabled: Boolean(env.HARNESS_LOCAL_ADMIN_USERNAME),
    };
  } catch {
    // URL errors can carry the entire credential-bearing input as a property.
    throw new Error("diagnostic_target_refused");
  }
}

function directory() {
  fs.mkdirSync(output, { recursive: true, mode: 0o700 });
  fs.chmodSync(output, 0o700);
}

function write(name, value) {
  directory();
  fs.writeFileSync(path.join(output, name), JSON.stringify(value) + "\n", {
    mode: 0o600,
  });
}

function failure(code) {
  write(`failure-${process.pid}.json`, { diagnostic_error: code });
}

function pool(config) {
  const { Pool } = webRequire("pg");
  const db = new Pool({
    connectionString: config.connectionString,
    max: 2,
    connectionTimeoutMillis: 2000,
    query_timeout: 2000,
    options:
      "-c statement_timeout=2000 -c log_parameter_max_length=0 -c log_parameter_max_length_on_error=0",
  });
  db.on("error", () => failure("diagnostic_pool"));
  return db;
}

// Raw IDs stay in this disposable schema; only independent random labels are exported.
const auditSql = `
create schema e2e_session_diagnostic;
create table e2e_session_diagnostic.record_label (
  session_id text primary key, record_label uuid not null unique default gen_random_uuid()
);
create function e2e_session_diagnostic.label(id text) returns uuid language sql as $$
  insert into e2e_session_diagnostic.record_label(session_id) values(id)
  on conflict(session_id) do update set session_id=excluded.session_id
  returning record_label
$$;
create table e2e_session_diagnostic.event (
  seq bigint generated always as identity, event_id uuid not null default gen_random_uuid(),
  record_label uuid not null,
  db_utc timestamptz not null,
  operation text not null, empty boolean not null, has_principal boolean not null,
  has_csrf boolean not null, has_oidc_state boolean not null,
  has_oidc_nonce boolean not null, has_pkce boolean not null, unexpired boolean not null,
  seconds_until_expiry double precision not null
);
create function e2e_session_diagnostic.record() returns trigger language plpgsql as $$
declare r session;
begin
  if TG_OP='DELETE' then r:=OLD; else r:=NEW; end if;
  insert into e2e_session_diagnostic.event values (
    default,default,e2e_session_diagnostic.label(r.id),clock_timestamp(),TG_OP,r.data='{}'::jsonb,r.data ? 'principal_id',
    r.data ? 'auth_csrf',r.data ? 'oidc_csrf',r.data ? 'oidc_nonce',
    r.data ? 'oidc_pkce_verifier',r.expiry_date>clock_timestamp(),
    extract(epoch from r.expiry_date-clock_timestamp())
  );
  return r;
end $$;
create trigger e2e_session_diagnostic after insert or update or delete on session
  for each row execute function e2e_session_diagnostic.record();`;

async function installAudit(client) {
  await client.query("begin");
  try {
    await client.query(auditSql);
    await client.query("commit");
  } catch (error) {
    await client.query("rollback");
    throw error;
  }
}

async function removeAudit(client) {
  await client.query(
    "drop trigger e2e_session_diagnostic on session; drop schema e2e_session_diagnostic cascade",
  );
}

function bool(value) {
  return value === true;
}
function seconds(value) {
  if (value === null || value === undefined) return null;
  const number = Number(value);
  return Number.isFinite(number) ? Math.round(number * 1000) / 1000 : null;
}
function utc(value) {
  const date = value instanceof Date ? value : new Date(value);
  if (!Number.isFinite(date.getTime()))
    throw new Error("diagnostic_timestamp_invalid");
  return date.toISOString();
}

function recordLabel(value) {
  if (
    typeof value !== "string" ||
    !/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(
      value,
    )
  ) {
    throw new Error("diagnostic_record_label_invalid");
  }
  return value;
}

function snapshot(row) {
  return {
    record_label: recordLabel(row.record_label),
    db_utc: utc(row.db_utc),
    row_present: bool(row.row_present),
    empty: bool(row.empty),
    has_principal: bool(row.has_principal),
    has_csrf: bool(row.has_csrf),
    has_oidc_state: bool(row.has_oidc_state),
    has_oidc_nonce: bool(row.has_oidc_nonce),
    has_pkce: bool(row.has_pkce),
    unexpired: bool(row.unexpired),
    seconds_until_expiry: seconds(row.seconds_until_expiry),
    principal_present: bool(row.principal_present),
    principal_verified: bool(row.principal_verified),
    local_principal: bool(row.local_principal),
    authorization_eligible: bool(row.authorization_eligible),
    issuer_matches: bool(row.issuer_matches),
    local_store_eligible: bool(row.local_store_eligible),
  };
}

function auditEvent(row) {
  if (
    !/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(
      row.event_id,
    )
  ) {
    throw new Error("diagnostic_event_invalid");
  }
  if (!["INSERT", "UPDATE", "DELETE"].includes(row.operation))
    throw new Error("diagnostic_operation_invalid");
  return {
    event: row.event_id,
    record_label: recordLabel(row.record_label),
    db_utc: utc(row.db_utc),
    operation: row.operation,
    empty: bool(row.empty),
    has_principal: bool(row.has_principal),
    has_csrf: bool(row.has_csrf),
    has_oidc_state: bool(row.has_oidc_state),
    has_oidc_nonce: bool(row.has_oidc_nonce),
    has_pkce: bool(row.has_pkce),
    unexpired: bool(row.unexpired),
    seconds_until_expiry: seconds(row.seconds_until_expiry),
  };
}

function sessionValue(header) {
  return header
    ?.split(";")
    .map((part) => part.trim())
    .find((part) => part.startsWith("id="))
    ?.slice(3);
}

function sessionId(value) {
  if (!value) return null;
  const decoded = decodeURIComponent(value);
  // cookie 0.18 SignedJar prefixes the value with a 44-byte base64 MAC.
  const id = decoded.slice(44);
  if (decoded.length !== 66 || !/^[A-Za-z0-9_-]{22}$/.test(id))
    throw new Error("diagnostic_cookie_shape_invalid");
  return id;
}

async function lookup(db, issuer, value, localEnabled) {
  const id = sessionId(value);
  if (!id) return null;
  const result = await db.query(
    `select e2e_session_diagnostic.label($1) as record_label,clock_timestamp() as db_utc,
    s.id is not null as row_present,coalesce(s.data='{}'::jsonb,false) as empty,
    coalesce(s.data ? 'principal_id',false) as has_principal,
    coalesce(s.data ? 'auth_csrf',false) as has_csrf,
    coalesce(s.data ? 'oidc_csrf',false) as has_oidc_state,
    coalesce(s.data ? 'oidc_nonce',false) as has_oidc_nonce,
    coalesce(s.data ? 'oidc_pkce_verifier',false) as has_pkce,
    coalesce(s.expiry_date>clock_timestamp(),false) as unexpired,
    extract(epoch from s.expiry_date-clock_timestamp()) as seconds_until_expiry,
    p.id is not null as principal_present,p.authorization_verified_at is not null as principal_verified,
    coalesce(p.identity_provider='local',false) as local_principal,
    coalesce(p.oidc_issuer=$2,false) as issuer_matches,
    coalesce((p.identity_provider='oidc' and p.oidc_issuer=$2) or
      (p.identity_provider='local' and $3 and exists(select 1 from local_admin a
        where a.principal_id=p.id and a.credential_version=p.local_verified_credential_version
          and a.credential_version::text=s.data->>'local_credential_version')),false) as authorization_eligible,
    coalesce(p.identity_provider!='local' or exists(select 1 from local_admin a
      where a.principal_id=p.id and a.credential_version::text=s.data->>'local_credential_version'),false)
      as local_store_eligible
    from (select 1) anchor left join session s on s.id=$1
    left join principal p on p.id::text=s.data->>'principal_id'`,
    [id, issuer, localEnabled],
  );
  return snapshot(result.rows[0]);
}

function classification(state) {
  if (!state) return "no_cookie";
  if (!state.row_present) return "absent";
  if (!state.unexpired) return "expired";
  if (state.empty) return "empty";
  if (!state.has_principal) return "pre_auth";
  if (
    !state.principal_present ||
    !state.principal_verified ||
    !state.local_store_eligible
  )
    return "ineligible";
  if (!state.local_principal && !state.issuer_matches) return "issuer_mismatch";
  if (!state.authorization_eligible) return "ineligible";
  return "eligible";
}

function installObserver(config) {
  const db = pool(config);
  const contexts = new WeakMap();
  const requests = new WeakMap();
  const cookieLabels = new Map();
  const pending = new Set();
  const playwright = webRequire("playwright-core");
  const label = (value) => {
    if (!value) return null;
    if (!cookieLabels.has(value)) cookieLabels.set(value, randomUUID());
    return cookieLabels.get(value);
  };
  const emit = (value) => {
    directory();
    fs.appendFileSync(
      path.join(output, `worker-${process.pid}.jsonl`),
      JSON.stringify(value) + "\n",
      { mode: 0o600 },
    );
  };
  const schedule = (action) => {
    if (pending.size >= 64) {
      failure("observer_capacity");
      return;
    }
    const promise = action().catch(() => failure("observer_capture"));
    pending.add(promise);
    promise.finally(() => pending.delete(promise));
  };
  globalThis[contextBinding] = (context, info) => {
    if (
      !Number.isSafeInteger(info.workerIndex) ||
      !/^[a-f0-9-]{1,128}$/.test(info.testId)
    ) {
      failure("observer_test_label");
      return;
    }
    const current = contexts.get(context);
    if (!current) {
      failure("observer_context_missing");
      return;
    }
    Object.assign(current, {
      worker_index: info.workerIndex,
      test_id: info.testId,
    });
  };
  function observe(context) {
    contexts.set(context, {
      context: randomUUID(),
      worker_index: null,
      test_id: null,
    });
    context.on("request", (request) => {
      const route = new URL(request.url()).pathname;
      if (!observedPaths.has(route)) return;
      const observation = {
        ...contexts.get(context),
        request: randomUUID(),
        phase: "request",
        path: route,
        observed_utc: new Date().toISOString(),
      };
      requests.set(request, observation);
      schedule(async () => {
        const value = sessionValue((await request.allHeaders()).cookie);
        const state = await lookup(
          db,
          config.issuer,
          value,
          config.localEnabled,
        );
        emit({
          ...observation,
          cookie_label: label(value),
          state,
          classification: classification(state),
        });
      });
    });
    context.on("response", (response) => {
      const observation = requests.get(response.request());
      if (!observation) return;
      schedule(async () => {
        const req = await response.request().allHeaders();
        const headers = await response.allHeaders();
        const before = sessionValue(req.cookie),
          after = sessionValue(headers["set-cookie"]);
        const requestState = await lookup(
          db,
          config.issuer,
          before,
          config.localEnabled,
        );
        const responseState = await lookup(
          db,
          config.issuer,
          after,
          config.localEnabled,
        );
        emit({
          ...observation,
          phase: "response",
          observed_utc: new Date().toISOString(),
          status: response.status(),
          server_utc: headers.date ? utc(headers.date) : null,
          request_cookie_label: label(before),
          response_cookie_label: label(after),
          request_state: requestState,
          response_state: responseState,
          request_classification: classification(requestState),
          response_classification: classification(responseState),
        });
      });
    });
    const close = context.close;
    context.close = async function (...args) {
      const result = await close.apply(this, args);
      await Promise.allSettled(pending);
      return result;
    };
  }
  for (const browserType of [
    playwright.chromium,
    playwright.firefox,
    playwright.webkit,
  ]) {
    const launch = browserType.launch;
    browserType.launch = async function (...args) {
      const browser = await launch.apply(this, args);
      const newContext = browser.newContext;
      browser.newContext = async function (...contextArgs) {
        const context = await newContext.apply(this, contextArgs);
        observe(context);
        return context;
      };
      return browser;
    };
  }
  process.once("beforeExit", () => {
    db.end().catch(() => failure("observer_pool_close"));
  });
}

async function finish(db) {
  try {
    const result = await db.query(
      "select * from e2e_session_diagnostic.event order by seq",
    );
    write("store-audit.json", result.rows.map(auditEvent));
  } finally {
    await removeAudit(db);
  }
}

async function run(config, args) {
  // Absolute node + resolved CLI: no PATH lookup decides which binary runs.
  const child = spawn(
    process.execPath,
    [webRequire.resolve("@playwright/test/cli"), "test", ...args],
    {
      cwd: path.join(root, "apps/web"),
      stdio: "inherit",
      env: {
        ...process.env,
        PATH: "/usr/local/bin:/usr/bin:/bin",
        E2E_SESSION_OBSERVER: "1",
        NODE_OPTIONS: `${process.env.NODE_OPTIONS || ""} --require=${__filename}`,
      },
    },
  );
  const exit = await new Promise((resolve) => {
    child.once("error", () => {
      failure("runner_spawn");
      resolve(1);
    });
    child.once("exit", (code, signal) => resolve(signal ? 1 : code));
  });
  const db = pool(config);
  try {
    await finish(db);
  } catch {
    failure("audit_export_cleanup");
  } finally {
    await db.end();
  }
  const failed = fs
    .readdirSync(output)
    .some((name) => name.startsWith("failure-"));
  return runnerResult(exit, failed);
}

function runnerResult(exit, captureFailed) {
  return exit || (captureFailed ? 1 : 0);
}

async function main() {
  try {
    const config = target(process.env);
    directory();
    if (process.argv[2] === "setup") {
      const db = pool(config);
      try {
        const client = await db.connect();
        try {
          await installAudit(client);
        } finally {
          client.release();
        }
      } finally {
        await db.end();
      }
      write("setup.json", { database: "urm", enabled: true });
      return 0;
    }
    if (process.argv[2] === "run")
      return await run(config, process.argv.slice(3));
    failure("diagnostic_command");
  } catch {
    failure("diagnostic_setup");
  }
  return 1;
}

module.exports = {
  target,
  snapshot,
  auditEvent,
  sessionValue,
  sessionId,
  lookup,
  classification,
  installAudit,
  removeAudit,
  runnerResult,
  installObserver,
  finish,
};
if (require.main?.filename === __filename)
  main()
    .then((code) => {
      process.exitCode = code;
    })
    .catch(() => {
      failure("runner_crash");
      process.exitCode = 1;
    });
else if (process.env.E2E_SESSION_OBSERVER === "1") {
  try {
    installObserver(target(process.env));
  } catch {
    failure("observer_setup");
  }
}
