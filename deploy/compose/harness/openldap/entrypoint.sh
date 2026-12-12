#!/bin/sh
# Старт OpenLDAP-стенда: при первом запуске — самоподписанный CA и сертификат
# сервера, cn=config из config.ldif через slapadd; затем slapd, ожидание
# ldapi, идемпотентное сидирование из /harness/directory-seed.json. Без
# аргументов держит slapd на переднем плане; с аргументами (как в CI)
# выполняет команду при работающем slapd и завершается с её кодом.
set -eu

HARNESS_DIR="${HARNESS_DIR:-/harness}"
SEED="${HARNESS_DIR}/directory-seed.json"
CONF_DIR=/etc/ldap/slapd.d
DATA_DIR=/var/lib/ldap
TLS_DIR=/var/lib/harness-tls
MARKER="${DATA_DIR}/.harness-configured"
ADMIN_PASSWORD="${HARNESS_OPENLDAP_ADMIN_PASSWORD:?обязательна}"

field() {
  python3 -c 'import json, sys
node = json.load(open(sys.argv[1]))
for key in sys.argv[2:]:
    node = node[int(key)] if isinstance(node, list) else node[key]
print(node)' "$SEED" "$@"
}

REALM=$(field realm)
BASE_DN=$(printf '%s' "$REALM" | awk -F. '{for(i=1;i<=NF;i++){printf "%sdc=%s",(i>1?",":""),$i}}')
BASE_OU_DN="ou=$(field base_ou),${BASE_DN}"
SVC_DN="uid=$(field service_account login),ou=$(field service_account ou),${BASE_OU_DN}"
SERVER_NAME="openldap.${REALM}"

if [ ! -f "$MARKER" ]; then
  echo "harness-openldap: первый старт — TLS и cn=config для ${BASE_DN}"
  rm -rf "${CONF_DIR:?}"/* "${DATA_DIR:?}"/*
  mkdir -p "$TLS_DIR"
  if [ ! -f "$TLS_DIR/ca.pem" ]; then
    # Расширения — чтобы цепочку принимала строгая проверка X.509 (Python ≥ 3.13,
    # OpenSSL 3): CA с basicConstraints и keyUsage, лист с SAN и serverAuth.
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 3650 \
      -subj "/O=URM harness/CN=URM harness CA" \
      -addext "basicConstraints=critical,CA:TRUE" \
      -addext "keyUsage=critical,keyCertSign,cRLSign" \
      -keyout "$TLS_DIR/ca-key.pem" -out "$TLS_DIR/ca.pem" 2>/dev/null
    openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
      -subj "/O=URM harness/CN=${SERVER_NAME}" \
      -addext "subjectAltName=DNS:${SERVER_NAME},DNS:openldap,DNS:localhost,DNS:$(hostname)" \
      -addext "basicConstraints=CA:FALSE" \
      -addext "keyUsage=critical,digitalSignature" \
      -addext "extendedKeyUsage=serverAuth" \
      -keyout "$TLS_DIR/key.pem" -out "$TLS_DIR/server.csr" 2>/dev/null
    openssl x509 -req -in "$TLS_DIR/server.csr" -CA "$TLS_DIR/ca.pem" -CAkey "$TLS_DIR/ca-key.pem" \
      -CAcreateserial -days 3650 -copy_extensions copy -out "$TLS_DIR/cert.pem" 2>/dev/null
    rm -f "$TLS_DIR/server.csr" "$TLS_DIR/ca-key.pem" "$TLS_DIR/ca.srl"
  fi
  chmod 0600 "$TLS_DIR/key.pem"
  ROOT_PW=$(slappasswd -s "$ADMIN_PASSWORD")
  sed -e "s|@BASE_DN@|${BASE_DN}|g" \
      -e "s|@BASE_OU_DN@|${BASE_OU_DN}|g" \
      -e "s|@SVC_DN@|${SVC_DN}|g" \
      -e "s|@ROOT_PW@|${ROOT_PW}|g" \
      -e "s|@TLS_DIR@|${TLS_DIR}|g" \
      "${HARNESS_DIR}/openldap/config.ldif" > /tmp/config.rendered.ldif
  slapadd -n 0 -F "$CONF_DIR" -l /tmp/config.rendered.ldif
  rm -f /tmp/config.rendered.ldif
  touch "$MARKER"
fi

# Без -u/-g: в образе compose процесс уже идёт от openldap (USER в
# Dockerfile), в джобе CI — от пользователя джобы. /run/slapd (ldapi-сокет)
# в образе создан заранее, в CI его нет.
mkdir -p /run/slapd
slapd -d 0 -h "ldap:/// ldaps:/// ldapi:///" -F "$CONF_DIR" &
SLAPD_PID=$!
trap 'kill "$SLAPD_PID" 2>/dev/null; wait "$SLAPD_PID" 2>/dev/null' INT TERM

ready=0
for _ in $(seq 1 60); do
  if ldapwhoami -H ldapi:/// -x -D "cn=admin,${BASE_DN}" -w "$ADMIN_PASSWORD" >/dev/null 2>&1; then ready=1; break; fi
  kill -0 "$SLAPD_PID" 2>/dev/null || break
  sleep 1
done
if [ "$ready" -ne 1 ]; then
  echo "harness-openldap: slapd не ответил по ldapi:/// (для диагностики запустите slapd с -d 256)" >&2
  kill "$SLAPD_PID" 2>/dev/null || true
  wait "$SLAPD_PID" 2>/dev/null || true
  exit 1
fi

HARNESS_BASE_DN="$BASE_DN" python3 "${HARNESS_DIR}/openldap/seed-directory.py"

if [ $# -eq 0 ]; then
  wait "$SLAPD_PID"
else
  set +e
  "$@"
  rc=$?
  set -e
  kill "$SLAPD_PID" 2>/dev/null || true
  wait "$SLAPD_PID" 2>/dev/null || true
  exit "$rc"
fi
