#!/usr/bin/env bash
set -euo pipefail

# Независимый grep поверх реального состояния: лог завершённого полного
# прогона и построчный дамп public-таблиц Postgres. Маркер —
# tests/common/mod.rs::leak_canary, известный только этому grep; список
# литералов не дублируется. Переменные приходят от джобы:
# URM_API_DATABASE_URL, LEAK_CANARY_PREFIX, REPORT_DIR.

mkdir -p "$REPORT_DIR"
umask 077
cd apps/api

grep -Eq "LEAK_CANARY_PREFIX:[[:space:]]&str[[:space:]]=[[:space:]]\"$LEAK_CANARY_PREFIX\"" crates/urm-api/tests/common/mod.rs \
  || { echo "LEAK_CANARY_PREFIX в .gitlab-ci.yml и tests/common/mod.rs разошёлся — гейт искал бы маркер, который никто не сажает"; exit 1; }

test -s "$REPORT_DIR/test.log" && test -f "$REPORT_DIR/run.exit" \
    && test "$(< "$REPORT_DIR/run.exit")" = 0 \
    || { echo "нет успешного полного прогона с захваченным логом"; exit 1; }

: > "$REPORT_DIR/dump.sql"
chmod 600 "$REPORT_DIR/dump.sql"

psql "$URM_API_DATABASE_URL" -Atc \
  "select quote_ident(schemaname) || '.' || quote_ident(tablename) from pg_tables where schemaname = 'public'" \
| while IFS= read -r table; do
    echo "== $table ==" >> "$REPORT_DIR/dump.sql"
    psql "$URM_API_DATABASE_URL" -c "\copy (select * from $table) to stdout" >> "$REPORT_DIR/dump.sql"
  done

test -s "$REPORT_DIR/dump.sql" \
  || { echo "дамп пуст — перечень таблиц не дал ни одной строки, гейт ничего не проверил"; exit 1; }

secret_rows=$(psql "$URM_API_DATABASE_URL" -Atc "select count(*) from secret")
if [ "${secret_rows:-0}" -le 0 ]; then
  echo "таблица secret пуста — тесты не насажали строк для проверки, позитивный контроль провален"
  exit 1
fi
echo "позитивный контроль: secret содержит $secret_rows строк(и)"

if grep -Fq "$LEAK_CANARY_PREFIX" "$REPORT_DIR/dump.sql"; then
  echo "утечка plaintext-секрета найдена в дампе Postgres — см. артефакт dump.sql"
  exit 1
fi

if grep -Fq "$LEAK_CANARY_PREFIX" "$REPORT_DIR/test.log"; then
  echo "утечка plaintext-секрета найдена в логе прогона тестов — см. артефакт test.log"
  exit 1
fi

cat "$REPORT_DIR/test.log"
echo "secret-leak-gate — маркер не найден ни в дампе, ни в логе"
