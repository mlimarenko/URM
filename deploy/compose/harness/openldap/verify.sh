#!/bin/sh
# Проверка OpenLDAP-стенда от лица разработчика URM — тот же формат, что у
# harness/samba/verify.sh, и те же ожидания из directory-seed.json. Выполняется
# внутри контейнера openldap: локально `make harness-verify`, в CI — джоба
# e2e-temporal внутри compose-сервиса openldap. Пишет отчёты people.txt/memberships.txt в
# HARNESS_REPORT_DIR для сравнения с другим каталогом (compare-directories.sh).
#
#   1. LDAPS отвечает; сертификат выдан CA стенда на openldap.<realm>.
#   2. Сервисная учётка читает всех людей и групп из сидов; memberOf и manager
#      (DN руководителя) совпадают.
#   3. Сервисная учётка пишет внутри базовой OU и не пишет вне её.
#   4. Простой bind по нешифрованному LDAP отвергается (confidentialityRequired).
#   5. ppolicy: короткий пароль и повтор из истории отвергаются при смене
#      пароля самим пользователем.
#   6. Выключение учётки: pwdAccountLockedTime делает bind невозможным (49),
#      снятие атрибута возвращает вход; состояние восстанавливается.
set -eu

HARNESS_DIR="${HARNESS_DIR:-/harness}"
SEED="${HARNESS_DIR}/directory-seed.json"
REPORT_DIR="${HARNESS_REPORT_DIR:-/tmp/harness-report}"
CA_FILE=/var/lib/harness-tls/ca.pem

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
SVC_LOGIN=$(field service_account login)
SVC_DN="uid=${SVC_LOGIN},ou=$(field service_account ou),${BASE_OU_DN}"
SVC_PASSWORD="${HARNESS_DIRECTORY_SERVICE_PASSWORD:?обязательна}"
USER_PASSWORD="${HARNESS_DIRECTORY_USER_PASSWORD:?обязательна}"
SERVER_NAME="openldap.${REALM}"
LDAPS="-x -H ldaps://localhost -o TLS_CACERT=${CA_FILE} -o TLS_REQCERT=demand"

step() { printf '\n== %s\n' "$*"; }
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }

step "1. LDAPS отвечает, сертификат от CA стенда на ${SERVER_NAME}"
for _ in $(seq 1 60); do
  if /usr/bin/ldapsearch $LDAPS -s base -b '' namingContexts >/dev/null 2>&1; then break; fi
  sleep 1
done
python3 - "$CA_FILE" "$SERVER_NAME" <<'EOF'
import socket, ssl, sys
ca, fqdn = sys.argv[1], sys.argv[2]
ctx = ssl.create_default_context(cafile=ca)
with socket.create_connection(("localhost", 636), timeout=10) as sock:
    with ctx.wrap_socket(sock, server_hostname=fqdn) as tls:
        cert = tls.getpeercert()
print("subject:", dict(x[0] for x in cert["subject"]), "issuer:", dict(x[0] for x in cert["issuer"]))
EOF

step "2. Сервисная учётка видит людей, группы, членство и руководителей из сидов по LDAPS"
PEOPLE_RAW=$(/usr/bin/ldapsearch $LDAPS -LLL -D "$SVC_DN" -w "$SVC_PASSWORD" -b "$BASE_OU_DN" \
  '(objectClass=inetOrgPerson)' uid memberOf manager)
ACTUAL_PEOPLE=$(printf '%s\n' "$PEOPLE_RAW" | awk '/^uid: /{print $2}' | sort)
EXPECTED_PEOPLE=$(python3 - "$SEED" <<'EOF'
import json, sys
print("\n".join(sorted(p["login"] for p in json.load(open(sys.argv[1]))["people"])))
EOF
)
[ "$ACTUAL_PEOPLE" = "$EXPECTED_PEOPLE" ] || { printf 'ожидалось:\n%s\nполучено:\n%s\n' "$EXPECTED_PEOPLE" "$ACTUAL_PEOPLE"; fail "люди не совпадают с сидами"; }
ACTUAL_GROUPS=$(/usr/bin/ldapsearch $LDAPS -LLL -D "$SVC_DN" -w "$SVC_PASSWORD" -b "$BASE_OU_DN" '(objectClass=groupOfNames)' cn \
  | awk '/^cn: /{print $2}' | sort)
EXPECTED_GROUPS=$(python3 - "$SEED" <<'EOF'
import json, sys
print("\n".join(sorted(g["name"] for g in json.load(open(sys.argv[1]))["groups"])))
EOF
)
[ "$ACTUAL_GROUPS" = "$EXPECTED_GROUPS" ] || fail "группы не совпадают с сидами"
ACTUAL_MEMBERSHIPS=$(printf '%s\n' "$PEOPLE_RAW" \
  | awk '/^uid: /{u=$2} /^memberOf: /{split($2,a,","); sub(/^cn=/,"",a[1]); print a[1]" "u}' | sort)
EXPECTED_MEMBERSHIPS=$(python3 - "$SEED" <<'EOF'
import json, sys
people = json.load(open(sys.argv[1]))["people"]
print("\n".join(sorted(f"{g} {p['login']}" for p in people for g in p["groups"])))
EOF
)
[ "$ACTUAL_MEMBERSHIPS" = "$EXPECTED_MEMBERSHIPS" ] || { printf 'ожидалось:\n%s\nполучено:\n%s\n' "$EXPECTED_MEMBERSHIPS" "$ACTUAL_MEMBERSHIPS"; fail "членство в группах не совпадает с сидами"; }
# Руководитель — реальный атрибут manager (DN), а не вывод из OU. Логин
# руководителя восстанавливаем из DN по карте dn→uid той же выдачи; сравнение
# идёт с логинами сидов, поэтому неверный или висячий DN его не проходит.
ACTUAL_MANAGERS=$(printf '%s\n' "$PEOPLE_RAW" | awk '
  /^dn: /{dn=substr($0, 5)}
  /^uid: /{login[dn]=$2}
  /^manager: /{manager[dn]=substr($0, 10)}
  END{for (d in manager) if (manager[d] in login) print login[manager[d]] " " login[d]}' | sort)
EXPECTED_MANAGERS=$(python3 - "$SEED" <<'EOF'
import json, sys
people = json.load(open(sys.argv[1]))["people"]
print("\n".join(sorted(f"{p['manager']} {p['login']}" for p in people if p.get("manager"))))
EOF
)
[ "$ACTUAL_MANAGERS" = "$EXPECTED_MANAGERS" ] || { printf 'ожидалось:\n%s\nполучено:\n%s\n' "$EXPECTED_MANAGERS" "$ACTUAL_MANAGERS"; fail "руководители не совпадают с сидами"; }
mkdir -p "$REPORT_DIR"
printf '%s\n' "$ACTUAL_PEOPLE" > "$REPORT_DIR/people.txt"
printf '%s\n' "$ACTUAL_MEMBERSHIPS" > "$REPORT_DIR/memberships.txt"
printf '%s\n' "$ACTUAL_MANAGERS" > "$REPORT_DIR/managers.txt"
printf '%s\n' "$ACTUAL_PEOPLE"
printf 'групп: %s, членств: %s, руководителей: %s, отчёт в %s\n' "$(printf '%s\n' "$ACTUAL_GROUPS" | wc -l)" "$(printf '%s\n' "$ACTUAL_MEMBERSHIPS" | wc -l)" "$(printf '%s\n' "$ACTUAL_MANAGERS" | wc -l)" "$REPORT_DIR"

step "3. Сервисная учётка пишет внутри ${BASE_OU_DN} и не пишет вне её"
printf 'dn: cn=urm-verify-probe,ou=Groups,%s\nobjectClass: groupOfNames\ncn: urm-verify-probe\nmember: %s\n' "$BASE_OU_DN" "$SVC_DN" \
  | /usr/bin/ldapadd $LDAPS -D "$SVC_DN" -w "$SVC_PASSWORD" >/dev/null
/usr/bin/ldapdelete $LDAPS -D "$SVC_DN" -w "$SVC_PASSWORD" "cn=urm-verify-probe,ou=Groups,${BASE_OU_DN}"
echo "внутри OU: группа создана и удалена от лица ${SVC_LOGIN}"
set +e
printf 'dn: ou=urm-outside,%s\nobjectClass: organizationalUnit\nou: urm-outside\n' "$BASE_DN" \
  | /usr/bin/ldapadd $LDAPS -D "$SVC_DN" -w "$SVC_PASSWORD" >/dev/null 2>&1
rc=$?
set -e
[ "$rc" -eq 50 ] || fail "ожидался insufficientAccessRights (50), получен код $rc"
echo "insufficientAccessRights — как и должно быть"

step "4. Простой bind по нешифрованному ldap:// отвергается"
set +e
/usr/bin/ldapwhoami -x -H ldap://localhost -D "$SVC_DN" -w "$SVC_PASSWORD" >/dev/null 2>&1
rc=$?
set -e
[ "$rc" -eq 13 ] || fail "ожидался confidentialityRequired (13), получен код $rc"
echo "confidentialityRequired — пароль ходит только по шифрованному каналу"

step "5. ppolicy: короткий пароль и повтор из истории отвергаются"
PROBE_LOGIN=$(field people 0 login)
PROBE_DN=$(printf '%s\n' "$PEOPLE_RAW" | awk -v u="$PROBE_LOGIN" '/^dn: /{d=substr($0,5)} /^uid: /{if($2==u)print d}')
set +e
/usr/bin/ldappasswd $LDAPS -D "$PROBE_DN" -w "$USER_PASSWORD" -s 'Ab1!' >/dev/null 2>&1
rc=$?
set -e
[ "$rc" -ne 0 ] || fail "короткий пароль принят"
# Промежуточный пароль уникален на прогон: ppolicy помнит историю между
# запусками verify.sh на одном томе.
ROTATED="Rotated-$(date +%s)-Passw0rd!"
/usr/bin/ldappasswd $LDAPS -D "$PROBE_DN" -w "$USER_PASSWORD" -s "$ROTATED" >/dev/null
set +e
/usr/bin/ldappasswd $LDAPS -D "$PROBE_DN" -w "$ROTATED" -s "$USER_PASSWORD" >/dev/null 2>&1
rc=$?
set -e
[ "$rc" -ne 0 ] || fail "пароль из истории принят"
# Возврат к паролю фикстуры — от rootdn, политика на него не действует.
/usr/bin/ldappasswd -H ldapi:/// -x -D "cn=admin,${BASE_DN}" -w "${HARNESS_OPENLDAP_ADMIN_PASSWORD:?обязательна}" -s "$USER_PASSWORD" "$PROBE_DN" >/dev/null
echo "короткий пароль и повтор из истории отвергнуты"

step "6. Выключение учётки: locked не биндится, снятие атрибута возвращает вход"
PROBE_DN=$(printf '%s\n' "$PEOPLE_RAW" | awk -v u="$PROBE_LOGIN" '/^dn: /{d=substr($0,5)} /^uid: /{if($2==u)print d}')
LOCK_TIME=000001010000Z
lock_account() {
  printf 'dn: %s\nchangetype: modify\nreplace: pwdAccountLockedTime\npwdAccountLockedTime: %s\n' \
    "$PROBE_DN" "$LOCK_TIME" | /usr/bin/ldapmodify $LDAPS -D "$SVC_DN" -w "$SVC_PASSWORD" >/dev/null
}
unlock_account() {
  printf 'dn: %s\nchangetype: modify\ndelete: pwdAccountLockedTime\n' "$PROBE_DN" \
    | /usr/bin/ldapmodify $LDAPS -D "$SVC_DN" -w "$SVC_PASSWORD" >/dev/null
}
# Прогон на существующем томе мог оставить учётку выключенной — начинаем с
# включённого состояния, чтобы проверка не зависела от прошлого запуска.
set +e
unlock_account 2>/dev/null
set -e
lock_account
set +e
/usr/bin/ldapwhoami $LDAPS -D "$PROBE_DN" -w "$USER_PASSWORD" >/dev/null 2>&1
rc_locked=$?
set -e
if [ "$rc_locked" -ne 49 ]; then
  set +e; unlock_account; set -e
  fail "выключенная учётка биндится: ожидался invalidCredentials (49), получен $rc_locked"
fi
echo "выключенная учётка ${PROBE_LOGIN}: bind rc=49"
unlock_account
set +e
/usr/bin/ldapwhoami $LDAPS -D "$PROBE_DN" -w "$USER_PASSWORD" >/dev/null 2>&1
rc_enabled=$?
set -e
[ "$rc_enabled" -eq 0 ] || fail "включённая учётка не биндится: rc=$rc_enabled"
echo "включённая учётка ${PROBE_LOGIN}: bind rc=0; состояние восстановлено"

printf '\nOK: стенд OpenLDAP соответствует %s\n' "$SEED"
