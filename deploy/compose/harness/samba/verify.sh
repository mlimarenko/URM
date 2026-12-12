#!/bin/sh
# Проверка стенда Samba AD-DC от лица разработчика URM. Выполняется внутри
# контейнера samba-ad (в нём есть openldap-clients, samba-tool и python3):
# локально — `make harness-verify`, в CI — compose-сервис в e2e-temporal. Один
# и тот же файл, чтобы локальная и CI-проверки не расходились.
#
# Утверждения (каждое падает отдельно, с кодом возврата команды под тестом):
#   1. LDAPS отвечает; сертификат — самоподписанный CA из provision, выданный
#      на FQDN контроллера в realm фикстуры.
#   2. Делегированная учётка читает по LDAPS всех людей и групп из сидов —
#      ровно те логины, что в directory-seed.json, с UPN-суффиксами из него,
#      а также manager (DN руководителя) там, где он задан сидами.
#   3. Делегированная учётка НЕ может создавать объекты вне базовой OU.
#   4. Простой bind по нешифрованному LDAP отвергается (strong auth required).
#   5. Политика паролей включена: слабый пароль отвергается.
#   6. Выключение учётки: бит ACCOUNTDISABLE (0x2) в userAccountControl делает
#      bind невозможным (49), снятие бита возвращает вход; состояние
#      восстанавливается.
set -eu

HARNESS_DIR="${HARNESS_DIR:-/harness}"
SEED="${HARNESS_DIR}/directory-seed.json"
CA_FILE=/var/lib/samba/private/tls/ca.pem

# field <ключ> [<ключ|индекс> …] — значение из сидов по пути ключей.
field() {
  python3 -c 'import json, sys
node = json.load(open(sys.argv[1]))
for key in sys.argv[2:]:
    node = node[int(key)] if isinstance(node, list) else node[key]
print(node)' "$SEED" "$@"
}

REALM=$(field realm)
BASE_OU=$(field base_ou)
DOMAIN_DN=$(printf '%s' "$REALM" | awk -F. '{for(i=1;i<=NF;i++){printf "%sDC=%s",(i>1?",":""),$i}}')
DELEGATED_DN="OU=${BASE_OU},${DOMAIN_DN}"
SVC_LOGIN=$(field service_account login)
SVC_DN="CN=${SVC_LOGIN},OU=$(field service_account ou),${DELEGATED_DN}"
SVC_PASSWORD="${HARNESS_DIRECTORY_SERVICE_PASSWORD:?обязательна}"
USER_PASSWORD="${HARNESS_DIRECTORY_USER_PASSWORD:?обязательна}"
step() { printf '\n== %s\n' "$*"; }
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }

# Samba выписывает сертификат контроллера на <NetBIOS-имя хоста>.<realm>:
# имя хоста режется до 15 символов (в CI имя контейнера раннера длиннее).
DC_FQDN="$(hostname | cut -c1-15 | tr '[:upper:]' '[:lower:]').${REALM}"

step "1. LDAPS отвечает, сертификат от CA provision на ${DC_FQDN}"
for _ in $(seq 1 60); do
  if /usr/bin/ldapsearch -x -H ldaps://localhost -o TLS_REQCERT=never -s base -b '' namingContexts >/dev/null 2>&1; then break; fi
  sleep 1
done
python3 - "$CA_FILE" "$DC_FQDN" <<'EOF'
import socket, ssl, sys
ca, fqdn = sys.argv[1], sys.argv[2]
ctx = ssl.create_default_context(cafile=ca)
# CA из provision Samba выпущен без Authority Key Identifier; строгая проверка
# X.509 (по умолчанию с Python 3.13 / OpenSSL 3) такой CA отвергает. Клиенты
# провайдера должны знать об этом же — см. README стенда.
ctx.verify_flags &= ~ssl.VERIFY_X509_STRICT
with socket.create_connection(("localhost", 636), timeout=10) as sock:
    with ctx.wrap_socket(sock, server_hostname=fqdn) as tls:
        cert = tls.getpeercert()
print("subject:", dict(x[0] for x in cert["subject"]), "issuer:", dict(x[0] for x in cert["issuer"]))
EOF

step "2. Делегированная учётка видит людей и группы из сидов по LDAPS"
ACTUAL_PEOPLE=$(/usr/bin/ldapsearch -x -LLL -H ldaps://localhost -o TLS_REQCERT=never \
  -D "$SVC_DN" -w "$SVC_PASSWORD" -b "$DELEGATED_DN" \
  '(&(objectClass=user)(!(objectClass=computer))(!(sAMAccountName='"$SVC_LOGIN"')))' sAMAccountName userPrincipalName \
  | awk '/^sAMAccountName: /{l=$2} /^userPrincipalName: /{print l" "$2}' | sort)
EXPECTED_PEOPLE=$(python3 - "$SEED" <<'EOF'
import json, sys
people = json.load(open(sys.argv[1]))["people"]
print("\n".join(sorted(f"{p['login']} {p['login']}@{p['upn_suffix']}" for p in people)))
EOF
)
[ "$ACTUAL_PEOPLE" = "$EXPECTED_PEOPLE" ] || { printf 'ожидалось:\n%s\nполучено:\n%s\n' "$EXPECTED_PEOPLE" "$ACTUAL_PEOPLE"; fail "люди/UPN не совпадают с сидами"; }
ACTUAL_GROUPS=$(/usr/bin/ldapsearch -x -LLL -H ldaps://localhost -o TLS_REQCERT=never \
  -D "$SVC_DN" -w "$SVC_PASSWORD" -b "$DELEGATED_DN" '(objectClass=group)' sAMAccountName \
  | awk '/^sAMAccountName: /{print $2}' | sort)
EXPECTED_GROUPS=$(python3 - "$SEED" <<'EOF'
import json, sys
print("\n".join(sorted(g["name"] for g in json.load(open(sys.argv[1]))["groups"])))
EOF
)
[ "$ACTUAL_GROUPS" = "$EXPECTED_GROUPS" ] || fail "группы не совпадают с сидами"
ACTUAL_MEMBERSHIPS=$(/usr/bin/ldapsearch -x -LLL -H ldaps://localhost -o TLS_REQCERT=never \
  -D "$SVC_DN" -w "$SVC_PASSWORD" -b "$DELEGATED_DN" \
  '(&(objectClass=user)(!(objectClass=computer))(!(sAMAccountName='"$SVC_LOGIN"')))' sAMAccountName memberOf \
  | awk '/^sAMAccountName: /{u=$2} /^memberOf: /{split($2,a,","); sub(/^CN=/,"",a[1]); print a[1]" "u}' | sort)
EXPECTED_MEMBERSHIPS=$(python3 - "$SEED" <<'EOF'
import json, sys
people = json.load(open(sys.argv[1]))["people"]
print("\n".join(sorted(f"{g} {p['login']}" for p in people for g in p["groups"])))
EOF
)
[ "$ACTUAL_MEMBERSHIPS" = "$EXPECTED_MEMBERSHIPS" ] || { printf 'ожидалось:\n%s\nполучено:\n%s\n' "$EXPECTED_MEMBERSHIPS" "$ACTUAL_MEMBERSHIPS"; fail "членство в группах не совпадает с сидами"; }
# Руководитель — реальный атрибут manager (DN), а не вывод из CN. Логин
# руководителя восстанавливаем из DN по карте dn→sAMAccountName той же выдачи;
# сравнение идёт с логинами сидов, поэтому неверный или висячий DN его не проходит.
ACTUAL_MANAGERS=$(/usr/bin/ldapsearch -x -LLL -H ldaps://localhost -o TLS_REQCERT=never \
  -D "$SVC_DN" -w "$SVC_PASSWORD" -b "$DELEGATED_DN" \
  '(&(objectClass=user)(!(objectClass=computer))(!(sAMAccountName='"$SVC_LOGIN"')))' sAMAccountName manager \
  | awk '
    /^dn: /{dn=substr($0, 5)}
    /^sAMAccountName: /{login[dn]=$2}
    /^manager: /{manager[dn]=substr($0, 10)}
    END{for (d in manager) if (manager[d] in login) print login[manager[d]] " " login[d]}' | sort)
EXPECTED_MANAGERS=$(python3 - "$SEED" <<'EOF'
import json, sys
people = json.load(open(sys.argv[1]))["people"]
print("\n".join(sorted(f"{p['manager']} {p['login']}" for p in people if p.get("manager"))))
EOF
)
[ "$ACTUAL_MANAGERS" = "$EXPECTED_MANAGERS" ] || { printf 'ожидалось:\n%s\nполучено:\n%s\n' "$EXPECTED_MANAGERS" "$ACTUAL_MANAGERS"; fail "руководители не совпадают с сидами"; }
# Отчёт в формате, общем для всех каталогов стенда (compare-directories.sh).
REPORT_DIR="${HARNESS_REPORT_DIR:-/tmp/harness-report}"
mkdir -p "$REPORT_DIR"
printf '%s\n' "$ACTUAL_PEOPLE" | awk '{print $1}' > "$REPORT_DIR/people.txt"
printf '%s\n' "$ACTUAL_MEMBERSHIPS" > "$REPORT_DIR/memberships.txt"
printf '%s\n' "$ACTUAL_MANAGERS" > "$REPORT_DIR/managers.txt"
printf '%s\n' "$ACTUAL_PEOPLE"
printf 'групп: %s, членств: %s, руководителей: %s, отчёт в %s\n' "$(printf '%s\n' "$ACTUAL_GROUPS" | wc -l)" "$(printf '%s\n' "$ACTUAL_MEMBERSHIPS" | wc -l)" "$(printf '%s\n' "$ACTUAL_MANAGERS" | wc -l)" "$REPORT_DIR"

step "3. Делегированная учётка пишет внутри ${DELEGATED_DN} и не пишет вне её"
printf 'dn: CN=urm-verify-probe,OU=Groups,%s\nobjectClass: group\nsAMAccountName: urm-verify-probe\n' "$DELEGATED_DN" \
  | /usr/bin/ldapadd -x -H ldaps://localhost -o TLS_REQCERT=never -D "$SVC_DN" -w "$SVC_PASSWORD" >/dev/null
/usr/bin/ldapdelete -x -H ldaps://localhost -o TLS_REQCERT=never -D "$SVC_DN" -w "$SVC_PASSWORD" "CN=urm-verify-probe,OU=Groups,${DELEGATED_DN}"
echo "внутри OU: группа создана и удалена от лица ${SVC_LOGIN}"
set +e
printf 'dn: CN=urm-outside,CN=Users,%s\nobjectClass: group\nsAMAccountName: urm-outside\n' "$DOMAIN_DN" \
  | /usr/bin/ldapadd -x -H ldaps://localhost -o TLS_REQCERT=never -D "$SVC_DN" -w "$SVC_PASSWORD" >/dev/null 2>&1
rc=$?
set -e
[ "$rc" -eq 50 ] || fail "ожидался insufficientAccessRights (50), получен код $rc"
echo "insufficientAccessRights — как и должно быть"

step "4. Простой bind по нешифрованному ldap:// отвергается"
set +e
/usr/bin/ldapwhoami -x -H ldap://localhost -D "$SVC_DN" -w "$SVC_PASSWORD" >/dev/null 2>&1
rc=$?
set -e
[ "$rc" -eq 8 ] || fail "ожидался strongerAuthRequired (8), получен код $rc"
echo "strongerAuthRequired — пароль ходит только по шифрованному каналу"

step "5. Политика паролей включена: короткий и несложный пароли отвергаются"
samba-tool domain passwordsettings show | grep -E 'complexity|Minimum password length'
PROBE_LOGIN=$(field people 0 login)
# Два независимых отказа: длина (сложный, но короче минимума) и сложность
# (достаточно длинный, но из одного класса символов) — иначе выключение
# одного правила прячется за другим.
for weak in 'Ab1!' 'abcdefghijkl'; do
  set +e
  samba-tool user setpassword "$PROBE_LOGIN" --newpassword="$weak" >/dev/null 2>&1
  rc=$?
  set -e
  [ "$rc" -ne 0 ] || fail "пароль '$weak' принят политикой"
done
echo "короткий и несложный пароли отвергнуты"

# Прежний пароль не должен переживать смену: Samba держит его рабочим
# `old password allowed period` минут (по умолчанию 60), и контракт
# directory.set_password на стенде иначе недоказуем. Сид обнуляет период.
[ "$(testparm -s --parameter-name 'old password allowed period' 2>/dev/null)" = "0" ] \
  || fail "old password allowed period не 0 — старый пароль переживает смену"
echo "old password allowed period=0: прежний пароль отсекается сразу после смены"

step "6. Выключение учётки: ACCOUNTDISABLE делает bind невозможным, снятие бита возвращает вход"
LDAPS_SVC="-x -H ldaps://localhost -o TLS_REQCERT=never -D $SVC_DN -w $SVC_PASSWORD"
# Пробный bind идёт под самой учёткой, а не сервисной: у LDAPS_SVC уже есть
# -D/-w, повторный -D ldapwhoami отвергает («-D previously specified»).
LDAPS_PROBE="-x -H ldaps://localhost -o TLS_REQCERT=never"
PROBE_DN=$(/usr/bin/ldapsearch $LDAPS_SVC -b "$DELEGATED_DN" \
  "(&(objectClass=user)(sAMAccountName=${PROBE_LOGIN}))" userAccountControl \
  | awk '/^dn: /{d=substr($0,5)} END{print d}')
UAC=$(/usr/bin/ldapsearch $LDAPS_SVC -b "$PROBE_DN" -s base userAccountControl \
  | awk '/^userAccountControl: /{print $2}')
# Бит 0x2 (ACCOUNTDISABLE): OR ставит, XOR после OR снимает, не трогая прочие.
DISABLED_UAC=$((UAC | 2))
ENABLED_UAC=$(((UAC | 2) ^ 2))
set_uac() {
  printf 'dn: %s\nchangetype: modify\nreplace: userAccountControl\nuserAccountControl: %s\n' \
    "$PROBE_DN" "$1" | /usr/bin/ldapmodify $LDAPS_SVC >/dev/null
}
set_uac "$DISABLED_UAC"
set +e
/usr/bin/ldapwhoami $LDAPS_PROBE -D "$PROBE_DN" -w "$USER_PASSWORD" >/dev/null 2>&1
rc_locked=$?
set -e
if [ "$rc_locked" -ne 49 ]; then
  set +e; set_uac "$ENABLED_UAC" 2>/dev/null; set -e
  fail "выключенная учётка биндится: ожидался invalidCredentials (49), получен $rc_locked"
fi
echo "выключенная учётка ${PROBE_LOGIN}: bind rc=49"
set_uac "$ENABLED_UAC"
set +e
/usr/bin/ldapwhoami $LDAPS_PROBE -D "$PROBE_DN" -w "$USER_PASSWORD" >/dev/null 2>&1
rc_enabled=$?
set -e
[ "$rc_enabled" -eq 0 ] || fail "включённая учётка не биндится: rc=$rc_enabled"
echo "включённая учётка ${PROBE_LOGIN}: bind rc=0; состояние восстановлено"

printf '\nOK: стенд Samba AD-DC соответствует %s\n' "$SEED"
