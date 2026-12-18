#!/bin/sh
# Self-hosted URM installer for Linux / macOS with Docker Compose.
# Supports three modes without rebuilding:
#   - local   (built-in local administrator account)
#   - oidc    (external OIDC provider, confidential client or PKCE public client)
#   - harness (local demo stack with Keycloak, Samba AD, OpenLDAP, Stalwart, Mailpit)
set -eu

fail() {
    printf '%s\n' "$1" >&2
    exit 1
}

usage() {
    cat <<'EOF'
Usage: sh install.sh [options]
  --auth MODE                  local (default), oidc, or harness
  --public-url URL             Public base URL (default: http://127.0.0.1:<port>)
  --port PORT                  Host HTTP port (default: 8080)
  --dir PATH                   Target directory when installing standalone (default: ./urm)
  --admin-user NAME            Initial local admin username for --auth local (default: admin)
  --oidc-issuer URL            OIDC issuer URL (for --auth oidc)
  --oidc-client-id ID          OIDC client ID (for --auth oidc)
  --oidc-client-secret SECRET  Optional OIDC client secret (omit for PKCE public client)
  --oidc-scopes SCOPES         Comma/space OIDC scopes (default: "profile email")
  --oidc-groups-claim CLAIM    OIDC groups claim or dotted path (default: groups)
  --oidc-display-name CLAIM    OIDC display name claim (default: preferred_username)
  --trusted-proxies CIDRS      Comma-separated trusted proxy CIDRs (X-Forwarded-For/Proto)
  --no-start                   Generate .env only without running docker compose up
  -h, --help                   Show this help text
EOF
}

auth_mode="local"
public_url=""
port="8080"
install_dir=""
admin_user="admin"
oidc_issuer=""
oidc_client_id=""
oidc_client_secret=""
oidc_scopes=""
oidc_groups_claim=""
oidc_display_name_claim=""
trusted_proxies=""
no_start="0"

while [ "$#" -gt 0 ]; do
    case "$1" in
        --auth) auth_mode=${2:-}; shift 2 ;;
        --public-url) public_url=${2:-}; shift 2 ;;
        --port) port=${2:-}; shift 2 ;;
        --dir) install_dir=${2:-}; shift 2 ;;
        --admin-user) admin_user=${2:-}; shift 2 ;;
        --oidc-issuer) oidc_issuer=${2:-}; shift 2 ;;
        --oidc-client-id) oidc_client_id=${2:-}; shift 2 ;;
        --oidc-client-secret) oidc_client_secret=${2:-}; shift 2 ;;
        --oidc-scopes) oidc_scopes=${2:-}; shift 2 ;;
        --oidc-groups-claim) oidc_groups_claim=${2:-}; shift 2 ;;
        --oidc-display-name) oidc_display_name_claim=${2:-}; shift 2 ;;
        --oidc-display-name-claim) oidc_display_name_claim=${2:-}; shift 2 ;;
        --trusted-proxies) trusted_proxies=${2:-}; shift 2 ;;
        --no-start) no_start="1"; shift 1 ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done

case "$auth_mode" in
    local|oidc|harness) ;;
    *) fail "Unsupported --auth mode: $auth_mode (expected local, oidc, or harness)" ;;
esac

case "$port" in
    ''|*[!0-9]*) fail "Invalid --port value: $port" ;;
esac

command -v docker >/dev/null 2>&1 || fail "Install Docker before running this script."
docker compose version >/dev/null 2>&1 || fail "Install Docker Compose v2 before running this script."
command -v python3 >/dev/null 2>&1 || fail "Install Python 3 before running this script."

if [ -f "deploy/compose/docker-compose.yml" ] && [ -f "deploy/compose/generate-env.py" ]; then
    repo_root=$(pwd)
else
    target=${install_dir:-./urm}
    if [ -e "$target" ]; then
        if [ -f "$target/deploy/compose/docker-compose.yml" ]; then
            repo_root=$(cd "$target" && pwd)
        else
            fail "Directory $target already exists and is not a URM checkout."
        fi
    else
        repo_url=${URM_REPO_URL:-https://github.com/mlimarenko/URM.git}
        if command -v git >/dev/null 2>&1; then
            git clone --depth 1 "$repo_url" "$target" || fail "Failed to clone URM repository."
            repo_root=$(cd "$target" && pwd)
        else
            fail "Install git or run this script from an extracted URM release directory."
        fi
    fi
fi

compose_file="$repo_root/deploy/compose/docker-compose.yml"
env_file="$repo_root/deploy/compose/.env"
generator="$repo_root/deploy/compose/generate-env.py"

[ -n "$public_url" ] || public_url="http://127.0.0.1:${port}"
session_cookie_secure="false"
case "$public_url" in
    https://*) session_cookie_secure="true" ;;
esac

oidc_redirect_uri="${public_url%/}/api/auth/callback"
if [ "$auth_mode" = "oidc" ]; then
    [ -n "$oidc_issuer" ] || fail "--oidc-issuer is required for --auth oidc"
    [ -n "$oidc_client_id" ] || fail "--oidc-client-id is required for --auth oidc"
elif [ "$auth_mode" = "harness" ]; then
    [ -n "$oidc_issuer" ] || oidc_issuer="http://keycloak:8080/realms/urm"
    [ -n "$oidc_client_id" ] || oidc_client_id="urm"
    [ -n "$oidc_client_secret" ] || oidc_client_secret="Harness-Cl1ent!"
    oidc_redirect_uri="http://localhost:${port}/api/auth/callback"
else
    oidc_redirect_uri=""
fi

if [ ! -f "$env_file" ]; then
    set -- "$env_file" --port "$port" --session-cookie-secure "$session_cookie_secure"
    if [ "$auth_mode" = "local" ]; then
        set -- "$@" --local-admin --admin-user "$admin_user"
    fi
    if [ -n "$oidc_issuer" ]; then
        set -- "$@" --oidc-issuer "$oidc_issuer" --oidc-client-id "$oidc_client_id" --oidc-redirect-uri "$oidc_redirect_uri"
    fi
    [ -z "$oidc_client_secret" ] || set -- "$@" --oidc-client-secret "$oidc_client_secret"
    [ -z "$oidc_scopes" ] || set -- "$@" --oidc-scopes "$oidc_scopes"
    [ -z "$oidc_groups_claim" ] || set -- "$@" --oidc-groups-claim "$oidc_groups_claim"
    [ -z "$oidc_display_name_claim" ] || set -- "$@" --oidc-display-name-claim "$oidc_display_name_claim"
    [ -z "$trusted_proxies" ] || set -- "$@" --trusted-proxies "$trusted_proxies"
    python3 "$generator" "$@"
else
    printf '%s\n' "Keeping existing $env_file unchanged."
fi

if [ "$no_start" = "1" ]; then
    printf '%s\n' "Generated configuration at $env_file (--no-start given)."
    exit 0
fi

if [ "$auth_mode" = "harness" ]; then
    docker compose --env-file "$env_file" -f "$compose_file" --profile harness up -d --build
else
    docker compose --env-file "$env_file" -f "$compose_file" up -d --build
fi

printf '%s\n' "URM is starting on $public_url (auth mode: $auth_mode)."
printf '%s\n' "Private runtime environment is stored with mode 0600 at: $env_file"
if [ "$auth_mode" = "local" ]; then
    printf '%s\n' "Sign in with URM_LOCAL_ADMIN_USERNAME and URM_LOCAL_ADMIN_PASSWORD from $env_file."
fi
