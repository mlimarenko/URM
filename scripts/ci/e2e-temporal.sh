#!/bin/sh
set -eu

# Сквозной прогон шаблона с Temporal: postgres + temporal + api + worker на
# профиле harness плюс каталог (samba-ad) и Keycloak, потому что api без
# достижимого OIDC-issuer не поднимается, а вход в api — только OIDC.
#
# Проверяет три утверждения URM-89:
#   1) запуск через API доходит до каталога и даёт `succeeded`;
#   2) убийство воркера посреди шага не теряет и не дублирует шаги;
#   3) значения секрета нет в истории шагов.
#
# Клиент (`scripts/ci/e2e-temporal.py`) ходит в api/keycloak по сетевым именам
# compose: имена `api`/`keycloak` не разрешаются с хоста, а issuer api берёт из
# `URM_OIDC_ISSUER=http://keycloak:8080/realms/urm`. Поэтому HTTP-часть — не
# curl на хосте, а тот же одноразовый `harness-tools`, что у `make harness-up`.
#
# Отдельное имя compose-проекта и свободные порты: стенд не должен спорить с
# параллельными compose-проектами на хосте (общий том postgres иначе ломает
# api «migration 1 was previously applied but has been modified»).

export COMPOSE_PROJECT_NAME=${E2E_COMPOSE_PROJECT_NAME:-urm-e2e-temporal}
case "$COMPOSE_PROJECT_NAME" in *[!a-z0-9_-]*|'') echo 'Invalid compose project name' >&2; exit 2;; esac
case "$COMPOSE_PROJECT_NAME" in [a-z0-9]*) ;; *) echo 'Invalid compose project prefix' >&2; exit 2;; esac
case "${E2E_SCENARIO:-all}" in all|confirmation|contact|acceptance|access|full-flow|mail-isolation) ;; *) echo 'Unknown E2E_SCENARIO' >&2; exit 2;; esac
URM_COMPOSE_ENV_FILE=${URM_COMPOSE_ENV_FILE:-deploy/compose/.env}
case "$URM_COMPOSE_ENV_FILE" in *[!a-zA-Z0-9_./-]*|'') echo 'Invalid private environment path' >&2; exit 2;; esac
[ -f "$URM_COMPOSE_ENV_FILE" ] || { echo 'Create private configuration with make compose-env first' >&2; exit 2; }
# The generated file contains shell-compatible assignments and no executable code.
# Use only a private file owned by the operator running this isolated harness.
set -a
. "$(realpath "$URM_COMPOSE_ENV_FILE")"
set +a
COMPOSE="docker compose --env-file $URM_COMPOSE_ENV_FILE -f deploy/compose/docker-compose.yml -p $COMPOSE_PROJECT_NAME"
if [ -n "${E2E_COMPOSE_OVERRIDE:-}" ]; then
  case "$E2E_COMPOSE_OVERRIDE" in *[!a-zA-Z0-9_./-]*) echo 'Invalid compose override path' >&2; exit 2;; esac
  case "$E2E_COMPOSE_OVERRIDE" in /*) ;; *) echo 'Compose override must be an absolute path' >&2; exit 2;; esac
  [ -f "$E2E_COMPOSE_OVERRIDE" ] || { echo 'Compose override file is missing' >&2; exit 2; }
  COMPOSE="$COMPOSE -f $E2E_COMPOSE_OVERRIDE"
fi
if [ "${URM_E2E_PREBUILT_API:-0}" = 1 ]; then
  : "${API_IMAGE_DIGEST_REF:?API build digest is required}" "${CI_COMMIT_SHA:?CI source is required}"
  COMPOSE="$COMPOSE -f deploy/compose/docker-compose.ci.yml"
fi
export URM_WORKER_INSTALL_DEV=1
# Realm разрешает callback и на api:8080, и на localhost:8080; клиент живёт в
# сети compose, ему нужен api:8080.
export URM_OIDC_ISSUER=${URM_OIDC_ISSUER:-http://keycloak:8080/realms/urm}
export URM_OIDC_CLIENT_ID=${URM_OIDC_CLIENT_ID:-urm}
export URM_OIDC_CLIENT_SECRET=${URM_OIDC_CLIENT_SECRET:-${HARNESS_KEYCLOAK_URM_CLIENT_SECRET:-Harness-Cl1ent!}}
export URM_OIDC_REDIRECT_URI=${URM_OIDC_REDIRECT_URI:-http://api:8080/api/auth/callback}

export API_HOST_PORT=${E2E_API_HOST_PORT:-18080}
export TEMPORAL_HOST_PORT=${E2E_TEMPORAL_HOST_PORT:-17233}
export WORKER_HOST_PORT=${E2E_WORKER_HOST_PORT:-18081}
export KEYCLOAK_HOST_PORT=${E2E_KEYCLOAK_HOST_PORT:-18180}
export SAMBA_LDAPS_HOST_PORT=${E2E_SAMBA_LDAPS_HOST_PORT:-16636}
export OPENLDAP_LDAPS_HOST_PORT=${E2E_OPENLDAP_LDAPS_HOST_PORT:-16637}
# Почтовый стенд: Stalwart администрирует ящики (mail.stalwart), Mailpit
# принимает письмо onboarding'а (notify.smtp). Пароль админки — тот же
# лабораторный дефолт, что у compose-профиля harness.
export HARNESS_STALWART_ADMIN_PASSWORD=${HARNESS_STALWART_ADMIN_PASSWORD:-Harness-Adm1n!}
export STALWART_ADMIN_HOST_PORT=${E2E_STALWART_ADMIN_HOST_PORT:-18182}
export MAILPIT_HOST_PORT=${E2E_MAILPIT_HOST_PORT:-18025}
# Синтетическая учётка браузерной фазы: один источник значений для формы
# onboarding и для проверок (Mailpit, ldapsearch). Логин держим ≤ 20 символов —
# столько допускает sAMAccountName в AD.
export E2E_RUN_ID=${E2E_RUN_ID:-$(date -u +%H%M%S)-$$}
export E2E_SYNTHETIC_LOGIN="e2e-${E2E_RUN_ID}"
# Почтовый домен — из сида, а не из AD-realm: EmailStr боевых действий
# отвергает зарезервированный .test, и configure-stalwart заводит домен из
# `mail_domain` (URM-136). Пустое значение — отказ, а не адрес по умолчанию.
E2E_MAIL_DOMAIN=$(sed -n 's/.*"mail_domain": "\([^"]*\)".*/\1/p' deploy/compose/harness/directory-seed.json | head -n1)
if [ -z "$E2E_MAIL_DOMAIN" ]; then
  echo "FAIL: mail_domain не найден в deploy/compose/harness/directory-seed.json" >&2
  exit 1
fi
export E2E_MAIL_DOMAIN
export E2E_SYNTHETIC_MAIL="${E2E_SYNTHETIC_LOGIN}@${E2E_MAIL_DOMAIN}"
export E2E_SYNTHETIC_PASSWORD="Run-${E2E_RUN_ID}-Pw1!"
export E2E_MANAGER_EMAIL="mgr-${E2E_RUN_ID}@${E2E_MAIL_DOMAIN}"
export E2E_DIRECTORY_SOURCE=e2e-temporal-samba
export E2E_MAIL_SOURCE=e2e-temporal-stalwart
export E2E_NOTIFY_SOURCE=e2e-temporal-mailpit
export E2E_DEFAULT_GROUP="CN=urm-all-staff,OU=Groups,OU=URM,DC=urm,DC=test"
export E2E_QUARANTINE_OU="OU=People,OU=URM,DC=urm,DC=test"
export HARNESS_SAMBA_ADMIN_PASSWORD=${HARNESS_SAMBA_ADMIN_PASSWORD:-Harness-Adm1n!}
export HARNESS_DIRECTORY_USER_PASSWORD=${HARNESS_DIRECTORY_USER_PASSWORD:-Harness-Us3r!}
export HARNESS_KEYCLOAK_ADMIN_PASSWORD=${HARNESS_KEYCLOAK_ADMIN_PASSWORD:-Harness-Adm1n!}
export HARNESS_KEYCLOAK_URM_CLIENT_SECRET=${HARNESS_KEYCLOAK_URM_CLIENT_SECRET:-Harness-Cl1ent!}
: "${URM_SESSION_SECRET:?URM_SESSION_SECRET required}"
: "${URM_MASTER_KEY_V1:?URM_MASTER_KEY_V1 required}"
: "${URM_INTERNAL_WORKER_TOKEN:?URM_INTERNAL_WORKER_TOKEN required}"

STATE=$(mktemp -d)
cleanup() {
  status=$?
  # Retry может скрыть failed run за успешным exit всей job. Сохраняем
  # диагностику до удаления стенда всегда, только в private artifacts.
  # Ошибка сбора не отменяет teardown и не меняет исходный exit status.
  (
    umask 077
    mkdir -p .ci/e2e-temporal || exit 0
    chmod 700 .ci/e2e-temporal || exit 0
    $COMPOSE --profile harness ps --all --format json \
      > .ci/e2e-temporal/container-status.json 2>&1 || true
    for container in $($COMPOSE --profile harness ps --all --quiet); do
      docker inspect --format '{{.Name}} exit={{.State.ExitCode}} oom={{.State.OOMKilled}} status={{.State.Status}}' "$container"
    done > .ci/e2e-temporal/container-exits.txt 2>&1 || true
    $COMPOSE --profile harness logs --no-color worker api postgres temporal stalwart mailpit keycloak samba-ad openldap \
      > .ci/e2e-temporal/stack.log 2>&1 || true
    chmod 600 .ci/e2e-temporal/container-status.json \
      .ci/e2e-temporal/container-exits.txt .ci/e2e-temporal/stack.log || true
  )
  $COMPOSE --profile harness down --volumes --remove-orphans >/dev/null 2>&1 || true
  rm -rf "$STATE"
  return "$status"
}
trap cleanup EXIT INT TERM

# В CI docker — сервис `docker:dind` в том же поде: контейнер становится Ready
# раньше, чем dockerd начинает слушать 2375, и первый же `docker compose` падает
# с «Cannot connect to the Docker daemon». Ждём сам демон по предикату с
# потолком, а не фиксированной паузой. Локально `docker info` отвечает сразу и
# цикл не крутится.
if ! timeout 120 sh -c 'until docker info >/dev/null 2>&1; do sleep 1; done'; then
  echo "FAIL: демон docker не ответил за 120 с на ${DOCKER_HOST:-локальном сокете}" >&2
  docker info >&2 2>&1 || true
  exit 1
fi

if [ "${URM_E2E_PREBUILT_API:-0}" = 1 ]; then
  docker pull "$API_IMAGE_DIGEST_REF"
  revision=$(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$API_IMAGE_DIGEST_REF")
  [ "$revision" = "$CI_COMMIT_SHA" ] || { echo "FAIL: API image source differs from checkout" >&2; exit 1; }
fi

# Keycloak зависит от samba-ad; realm импортируется до старта api, иначе api не
# проходит OIDC discovery и не становится здоровым.
$COMPOSE --profile harness config --quiet
$COMPOSE --profile harness up -d --build --wait samba-ad openldap keycloak
$COMPOSE --profile harness run --rm --no-deps harness-tools python3 /harness/keycloak/import-realm.py
$COMPOSE --profile harness up -d --build --wait postgres temporal api worker stalwart mailpit
# Почтовый домен urm.lab (не зарезервированный .test: EmailStr боевых
# действий отвергает .test) и relay на Mailpit: без домена mail.create_mailbox из
# onboarding-шаблона отвергается. Один путь с `make harness-up`.
$COMPOSE --profile harness run --rm --no-deps harness-tools python3 /harness/mail/configure-stalwart.py

# The confirmation slice reuses this stand and installed native checks. Provider
# contract jobs are independent receipts, not prerequisites to repeat locally.
confirmation() {
  # Keep this identity separate from the earlier onboarding/offboarding scenario.
  export E2E_SYNTHETIC_LOGIN="c-$E2E_SYNTHETIC_LOGIN"
  export E2E_SYNTHETIC_MAIL="$E2E_SYNTHETIC_LOGIN@$E2E_MAIL_DOMAIN"
  $COMPOSE cp samba-ad:/var/lib/samba/private/tls/ca.pem "$STATE/ca.pem"
  E2E_CA_PEM=$(cat "$STATE/ca.pem")
  export E2E_CA_PEM
  $COMPOSE --profile harness run --rm --no-deps -e E2E_CA_PEM -e E2E_MANAGER_EMAIL -e E2E_SYNTHETIC_LOGIN -e E2E_MAIL_DOMAIN harness-tools python3 /ci/e2e-temporal.py seed
  invalid_login=0
  [ "${E2E_SCENARIO:-all}" != acceptance ] || invalid_login=1
  $COMPOSE --profile harness run --rm --no-deps -e E2E_INVALID_LOGIN="$invalid_login" -e E2E_FORM_PHASE=confirmation-prepare e2e-playwright sh -ec 'npm ci --no-audit --no-fund && npx playwright test e2e/run-forms.spec.ts --project=desktop'
  $COMPOSE stop -t 5 worker api
  $COMPOSE --profile harness up -d --wait --wait-timeout 120 api worker
  $COMPOSE --profile harness run --rm --no-deps -e HARNESS_STALWART_ADMIN_PASSWORD -e E2E_FORM_PHASE=confirmation-resume e2e-playwright sh -ec 'npx playwright test e2e/run-forms.spec.ts --project=desktop'
  $COMPOSE exec -T samba-ad /usr/bin/ldapsearch -x -H ldaps://samba-ad.urm.test \
    -o TLS_CACERT=/var/lib/samba/private/tls/ca.pem \
    -D "CN=Administrator,CN=Users,DC=urm,DC=test" -w "$HARNESS_SAMBA_ADMIN_PASSWORD" \
    -b "DC=urm,DC=test" "(sAMAccountName=$E2E_SYNTHETIC_LOGIN)" mail > "$STATE/confirmed-directory.txt"
  if ! grep -Fqx "mail: $E2E_SYNTHETIC_MAIL" "$STATE/confirmed-directory.txt"; then
    echo 'FAIL: native directory does not hold the confirmed address' >&2
    exit 1
  fi
  echo 'OK: native directory holds the confirmed address'
  $COMPOSE cp scripts/ci/assert-run-snapshot.py worker:/tmp/assert-run-snapshot.py
  $COMPOSE --profile harness run --rm --no-deps e2e-playwright \
    sh -ec 'cat "../../.ci/e2e-temporal/e2e-confirm-$E2E_RUN_ID.json"' > "$STATE/confirmation-receipt.json"
  $COMPOSE cp "$STATE/confirmation-receipt.json" worker:/tmp/confirmation-receipt.json
  $COMPOSE exec -T -e E2E_SYNTHETIC_PASSWORD -e E2E_SYNTHETIC_MAIL -e HARNESS_STALWART_ADMIN_PASSWORD worker \
    python /tmp/assert-run-snapshot.py /tmp/confirmation-receipt.json
}
if [ "${E2E_SCENARIO:-all}" = contact ] || [ "${E2E_SCENARIO:-all}" = access ] || [ "${E2E_SCENARIO:-all}" = full-flow ] || [ "${E2E_SCENARIO:-all}" = mail-isolation ]; then
  $COMPOSE cp samba-ad:/var/lib/samba/private/tls/ca.pem "$STATE/ca.pem"
  E2E_CA_PEM=$(cat "$STATE/ca.pem")
  export E2E_CA_PEM
  $COMPOSE --profile harness run --rm --no-deps -e E2E_CA_PEM -e E2E_MANAGER_EMAIL -e E2E_SYNTHETIC_LOGIN -e E2E_MAIL_DOMAIN harness-tools python3 /ci/e2e-temporal.py seed
  if [ "${E2E_SCENARIO:-all}" = full-flow ] || [ "${E2E_SCENARIO:-all}" = mail-isolation ]; then
    $COMPOSE --profile harness run --rm --no-deps e2e-playwright \
      sh -ec 'npm ci --no-audit --no-fund && npx playwright test e2e/full-flow.spec.ts --project=desktop'
    if [ "${E2E_SCENARIO:-all}" = mail-isolation ]; then
      confirmation
    fi
    exit 0
  fi
  if [ "${E2E_SCENARIO:-all}" = access ]; then
    $COMPOSE --profile harness run --rm --no-deps e2e-playwright \
      sh -ec 'npm ci --no-audit --no-fund && npx playwright test e2e/access-grants.spec.ts --project=desktop --project=narrow'
    exit 0
  fi
  $COMPOSE --profile harness run --rm --no-deps -e HARNESS_STALWART_ADMIN_PASSWORD -e E2E_FORM_PHASE=confirmation-contact e2e-playwright sh -ec 'npm ci --no-audit --no-fund && npx playwright test e2e/run-forms.spec.ts --project=desktop'
  $COMPOSE exec -T samba-ad /usr/bin/ldapsearch -x -H ldaps://samba-ad.urm.test \
    -o TLS_CACERT=/var/lib/samba/private/tls/ca.pem \
    -D "CN=Administrator,CN=Users,DC=urm,DC=test" -w "$HARNESS_SAMBA_ADMIN_PASSWORD" \
    -b "DC=urm,DC=test" "(sAMAccountName=$E2E_SYNTHETIC_LOGIN)" mail > "$STATE/contact-directory.txt"
  grep -Fqx "mail: $E2E_MANAGER_EMAIL" "$STATE/contact-directory.txt" || { echo 'FAIL: native directory contact address differs' >&2; exit 1; }
  echo 'OK: native contact address retained without mailbox mutation'
  exit 0
fi
if [ "${E2E_SCENARIO:-all}" = confirmation ]; then
  confirmation
  exit 0
fi
if [ "${E2E_SCENARIO:-all}" = acceptance ]; then
  confirmation
  $COMPOSE --profile harness run --rm --no-deps e2e-playwright \
    sh -ec 'npx playwright test e2e/access-grants.spec.ts --project=desktop --project=narrow'
  exit 0
fi

# Проверки прежних harness jobs исполняются до сценария Temporal, на том же
# compose-контракте и pinned образах. Тесты каталога остаются внутри контейнера
# своего диалекта: localhost, локальный CA и имена сертификата не меняются.
$COMPOSE exec -T temporal temporal operator cluster health --address temporal:7233
mkdir -p .ci/harness/samba-ad .ci/harness/openldap
# Значения берём из владельцев compose-контракта, не дублируем их defaults
# в runner. Вывод попадает только в переменные, не в job log.
CONTRACT_DATABASE_URL=$($COMPOSE exec -T postgres sh -ec 'printf "postgres://%s:%s@postgres:5432/%s" "$POSTGRES_USER" "$POSTGRES_PASSWORD" "$POSTGRES_DB"')
HARNESS_STALWART_ADMIN_PASSWORD=$($COMPOSE --profile harness run --rm --no-deps harness-tools sh -ec 'printf %s "$HARNESS_STALWART_ADMIN_PASSWORD"')
export HARNESS_STALWART_ADMIN_PASSWORD
for service in samba-ad openldap; do
  $COMPOSE exec -T "$service" sh /harness/"$(
    [ "$service" = samba-ad ] && printf samba || printf openldap
  )"/verify.sh
  $COMPOSE cp "$service:/tmp/harness-report/." ".ci/harness/$service/"
done
sh deploy/compose/harness/compare-directories.sh .ci/harness/samba-ad .ci/harness/openldap
$COMPOSE --profile harness run --rm --no-deps harness-tools python3 /harness/keycloak/verify.py
$COMPOSE --profile harness run --rm --no-deps harness-tools python3 /harness/mail/verify.py

$COMPOSE cp mailpit-tls:/mailpit-ca/ca.pem "$STATE/mailpit-ca.pem"
for service in samba-ad openldap; do
  $COMPOSE exec -T --user root "$service" mkdir -p /ci/apps/api/crates/urm-api/src /ci/scripts/ci /ci/deploy/compose
  $COMPOSE cp apps/worker "$service:/ci/apps/worker"
  $COMPOSE cp apps/api/crates/urm-api/migrations "$service:/ci/apps/api/crates/urm-api/migrations"
  $COMPOSE cp apps/api/crates/urm-api/src/reports "$service:/ci/apps/api/crates/urm-api/src/reports"
  $COMPOSE cp scripts/ci/run-contract-tests.sh "$service:/ci/scripts/ci/run-contract-tests.sh"
  $COMPOSE cp deploy/compose/harness "$service:/ci/deploy/compose/harness"
  $COMPOSE cp "$STATE/mailpit-ca.pem" "$service:/tmp/mailpit-ca.pem"
  if [ "$service" = samba-ad ]; then
    dialect=active_directory
    $COMPOSE exec -T --user root "$service" sh -ec 'apk add --no-cache curl postgresql-client bash >/dev/null; curl -LsSf https://astral.sh/uv/install.sh | sh >/dev/null'
  else
    dialect=openldap
    $COMPOSE exec -T --user root "$service" sh -ec 'apt-get update -qq; apt-get install -y -qq --no-install-recommends curl postgresql-client; curl -LsSf https://astral.sh/uv/install.sh | sh >/dev/null'
  fi
  $COMPOSE exec -T --user root \
    -e CI_PROJECT_DIR=/ci -e "URM_CONTRACT_DIALECTS=$dialect" \
    -e SAMBA_LDAPS_HOST_PORT=636 -e OPENLDAP_LDAPS_HOST_PORT=636 \
    -e "URM_API_DATABASE_URL=$CONTRACT_DATABASE_URL" \
    -e HARNESS_DIRECTORY_USER_PASSWORD -e HARNESS_SAMBA_ADMIN_PASSWORD \
    -e HARNESS_STALWART_ADMIN_PASSWORD \
    -e HARNESS_STALWART_URL=http://stalwart:8080 \
    -e HARNESS_STALWART_SMTP_HOST=stalwart -e HARNESS_MAILPIT_URL=https://mailpit:8025 \
    -e SSL_CERT_FILE=/tmp/mailpit-ca-bundle.pem \
    -e HARNESS_MAILPIT_HOST=mailpit \
    "$service" sh -ec 'sh /ci/deploy/compose/harness/mail/trust-ca.sh /tmp/mailpit-ca.pem "$SSL_CERT_FILE"; for host in postgres stalwart mailpit; do getent hosts "$host"; done; exec sh /ci/scripts/ci/run-contract-tests.sh tests/contract'
done

# Контрактные тесты изменяют лабораторные каталоги и почту. Начинаем сценарий
# убийства worker/UI с чистых сидов, как когда jobs были раздельными. Это только
# изолированный compose-проект; production никогда не участвует в этом пути.
$COMPOSE --profile harness down --volumes --remove-orphans
$COMPOSE --profile harness up -d --build --wait samba-ad keycloak
$COMPOSE --profile harness run --rm --no-deps harness-tools python3 /harness/keycloak/import-realm.py
$COMPOSE --profile harness up -d --build --wait postgres temporal api worker stalwart mailpit
$COMPOSE --profile harness run --rm --no-deps harness-tools python3 /harness/mail/configure-stalwart.py

# Самоподписанный CA Харнесса едет в конфиг источника: без него ldap3 отвергает
# LDAPS samba-ad (в системном доверенном хранилище его нет).
$COMPOSE cp samba-ad:/var/lib/samba/private/tls/ca.pem "$STATE/ca.pem"
E2E_CA_PEM=$(cat "$STATE/ca.pem")
export E2E_CA_PEM

# CA передаётся содержимым, а не bind-mount каталога: под DinD демон живёт в
# отдельном контейнере и монтирует пути из СВОЕЙ файловой системы, где $STATE
# сборочного контейнера не существует — /state оказывался пустым.
client() {
  $COMPOSE --profile harness run --rm --no-deps \
    -e E2E_CA_PEM -e E2E_MANAGER_EMAIL -e E2E_SYNTHETIC_LOGIN -e E2E_MAIL_DOMAIN \
    harness-tools python3 /ci/e2e-temporal.py "$@"
}

client setup

# Убить воркер посреди шага hold (действие e2e.wait_for_flag держит шаг), вернуть
# его и создать флаг уже на новом воркере: возобновлённый activity завершится, а
# шаг grant выполнится ровно один раз.
$COMPOSE stop -t 5 worker
$COMPOSE start worker
$COMPOSE exec -T worker touch /tmp/e2e-hold.flag

client assert

# Two sequential portal answers. Only API/worker restart; Postgres and Temporal
# retain the same run and pending B wait. The browser stores only identity receipts.
$COMPOSE --profile harness run --rm --no-deps -e E2E_FORM_PHASE=prepare e2e-playwright \
  sh -ec 'npm ci --no-audit --no-fund && npx playwright test e2e/run-forms.spec.ts --project=desktop --project=narrow'
$COMPOSE stop -t 5 worker api
$COMPOSE --profile harness up -d --wait --wait-timeout 120 api worker
$COMPOSE --profile harness run --rm --no-deps -e E2E_FORM_PHASE=resume e2e-playwright \
  sh -ec 'npx playwright test e2e/run-forms.spec.ts --project=desktop --project=narrow'
$COMPOSE cp scripts/ci/assert-run-snapshot.py worker:/tmp/assert-run-snapshot.py
for viewport in desktop narrow; do
  $COMPOSE cp ".ci/e2e-temporal/e2e-forms-${E2E_RUN_ID}-${viewport}.json" worker:/tmp/run-form-receipt.json
  $COMPOSE exec -T worker python /tmp/assert-run-snapshot.py /tmp/run-form-receipt.json
done

# Эффект в каталоге, которого требует критерий выхода: Ada Engine — в urm-vpn.
# Абсолютный путь: в образе smblds `ldapsearch` в PATH — обёртка Samba,
# которая не принимает `-o`/`-w`; нужен OpenLDAP-инструмент из /usr/bin (тот же
# путь, что у healthcheck samba-ad в compose).
$COMPOSE exec -T samba-ad /usr/bin/ldapsearch -x -H ldaps://localhost -o TLS_REQCERT=never \
  -D "CN=Administrator,CN=Users,DC=urm,DC=test" -w "$HARNESS_SAMBA_ADMIN_PASSWORD" \
  -b "CN=urm-vpn,OU=Groups,OU=URM,DC=urm,DC=test" member > "$STATE/group.txt"
if ! grep -q "CN=Ada Engine" "$STATE/group.txt"; then
  echo "FAIL: членства в каталоге нет" >&2
  cat "$STATE/group.txt" >&2
  exit 1
fi
echo "OK: эффект в каталоге — Ada Engine в urm-vpn"

# Ревизия рантайма в артефакт: джоба доказывает, что стенд поднят из ожидаемого
# коммита (image:api:build вшивает URM_GIT_REVISION/URM_BUILT_AT).
mkdir -p .ci/e2e-temporal
client revision > .ci/e2e-temporal/revision.json
cat .ci/e2e-temporal/revision.json

# Браузерная фаза: реальный onboarding и offboarding из UI на этом же стенде.
# Сервис e2e-playwright — тот же образ Playwright, что у джобы e2e, в сети
# compose; снимки и отчёт ложатся в артефакты джобы.
echo "==> браузерный сценарий: onboarding и offboarding из UI"
$COMPOSE --profile harness run --rm --no-deps e2e-playwright

client assert-mail

# Offboarding переместил синтетическую учётку в карантинный OU: поиск по базе
# домена её находит, но уже под OU=People, а не под OU=URM.
$COMPOSE exec -T samba-ad /usr/bin/ldapsearch -x -H ldaps://localhost -o TLS_REQCERT=never \
  -D "CN=Administrator,CN=Users,DC=urm,DC=test" -w "$HARNESS_SAMBA_ADMIN_PASSWORD" \
  -b "DC=urm,DC=test" "(sAMAccountName=$E2E_SYNTHETIC_LOGIN)" dn > "$STATE/synthetic.txt"
if ! grep -q "OU=People,OU=URM,DC=urm,DC=test" "$STATE/synthetic.txt"; then
  echo "FAIL: offboarding не переместил $E2E_SYNTHETIC_LOGIN в карантин" >&2
  cat "$STATE/synthetic.txt" >&2
  exit 1
fi
echo "OK: offboarding переместил $E2E_SYNTHETIC_LOGIN в карантин"

confirmation

# The core portal suite needs its own native Keycloak fixture, not the LDAP
# realm used above. Reuse the same disposable project only after all previous
# provider/Temporal assertions; never replace their realm or seed mid-scenario.
if [ "${CI:-}" = true ] || [ "${CI:-}" = 1 ]; then
  $COMPOSE --profile harness down --volumes --remove-orphans
  export URM_BOOTSTRAP_ADMIN_GROUP=urm-admin
  export URM_OIDC_CLIENT_SECRET="$HARNESS_KEYCLOAK_URM_CLIENT_SECRET"
  export URM_LOCAL_ADMIN_USERNAME=e2e-local-owner
  export URM_LOCAL_ADMIN_PASSWORD="$E2E_SYNTHETIC_PASSWORD"
  $COMPOSE --profile harness up -d --wait keycloak
  core_browser() {
    $COMPOSE --profile harness run --rm --no-deps --workdir /work \
      -e HARNESS_KEYCLOAK_URL=http://keycloak:8080 \
      -e HARNESS_KEYCLOAK_ADMIN_PASSWORD \
      -e HARNESS_KEYCLOAK_E2E_CLIENT_SECRET="$HARNESS_KEYCLOAK_URM_CLIENT_SECRET" \
      -e HARNESS_KEYCLOAK_E2E_ADMIN_PASSWORD="$E2E_SYNTHETIC_PASSWORD" \
      -e HARNESS_KEYCLOAK_E2E_VIEWER_PASSWORD="$E2E_SYNTHETIC_PASSWORD" \
      -e HARNESS_KEYCLOAK_E2E_GUEST_PASSWORD="$E2E_SYNTHETIC_PASSWORD" \
      -e HARNESS_LOCAL_ADMIN_USERNAME="$URM_LOCAL_ADMIN_USERNAME" \
      -e HARNESS_LOCAL_ADMIN_PASSWORD="$URM_LOCAL_ADMIN_PASSWORD" \
      -e URM_API_DATABASE_URL="$CONTRACT_DATABASE_URL" \
      -e E2E_FULL_STACK=0 -e E2E_SESSION_DIAGNOSTICS=1 \
      e2e-playwright "$@"
  }
  core_browser sh -ec 'npm ci --prefix apps/web --no-audit --no-fund && node apps/web/e2e/oidc-fixtures/setup-realm.mjs'
  # Core seeds are manifest/read-model fixtures: an installed worker would
  # replace their catalog and consume their historical grants. Real worker and
  # Temporal behavior has already been asserted in the preceding stand.
  $COMPOSE --profile harness up -d --build --wait postgres api
  core_browser sh -ec 'node /work/scripts/ci/e2e-session-diagnostics.cjs setup && sh /work/scripts/ci/e2e-seed.sh && node /work/scripts/ci/e2e-session-diagnostics.cjs run'
fi
echo "OK: e2e-temporal прошёл все утверждения, включая браузерный сценарий"
