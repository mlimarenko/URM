"""Контрактный набор F-02: отчёт «мёртвые учётки» поверх живого каталога
proof-harness (Samba AD / OpenLDAP), а не синтетических строк.

Отчёт читает таблицу `account`; её наполняет синхронизация каталога, поэтому
доказать критерий «отчёт находит включённую без входа N дней учётку из
harness и не находит недавно вошедшую» можно только взяв идентичности из
живого каталога. Тест берёт две учётки через тот же плагин, что и остальной
контрактный набор, заводит их в Postgres и исполняет SQL отчёта, вшитый в
`apps/api/crates/urm-api/src/reports.rs` через `include_str!` — так запрос
эндпоинта и его e2e-доказательство не расходятся.

Запуск: ``make harness-up`` (каталог) плюс Postgres со схемой URM, на который
указывает ``URM_API_DATABASE_URL``. В контрактных джобах
(`e2e-temporal`, внутри каждого каталога) Postgres приходит compose-сервисом.
Без Postgres набор пропускается, а не падает."""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path
from uuid import uuid4

import pytest
from urm_directory_ldap.plugin import _list_users

from .conftest import DirectoryFixture

_REPO_ROOT = Path(__file__).resolve().parents[4]
_REPORTS_SQL_DIR = _REPO_ROOT / "apps/api/crates/urm-api/src/reports"
_SCHEMA_SQL = _REPO_ROOT / "apps/api/crates/urm-api/migrations/0001_init.sql"
_LIST_SQL = _REPORTS_SQL_DIR / "dead_accounts_list.sql"
_COUNT_SQL = _REPORTS_SQL_DIR / "dead_accounts_count.sql"

#: Сколько учёток нужно, чтобы отличить «никогда не входил» от «вошёл недавно».
_REQUIRED_ACCOUNTS = 2

pytestmark = [
    pytest.mark.contract,
    pytest.mark.skipif(
        not os.environ.get("URM_API_DATABASE_URL") or shutil.which("psql") is None,
        reason=(
            "нужен Postgres со схемой URM и `psql`: задайте URM_API_DATABASE_URL "
            "(в harness-джобах Postgres приходит сервисом) — отчёт «мёртвые учётки» "
            "не запускается без своей базы"
        ),
    ),
]


def _psql(sql: str) -> str:
    """Выполнить SQL и вернуть вывод `-A -t -q` (по строке на запись).

    `-q` убирает командные теги (`INSERT 0 1`, `PREPARE`) — иначе они
    примешиваются к возвращённому `returning id` и строкам `execute`.
    """
    result = subprocess.run(
        [
            "psql",
            os.environ["URM_API_DATABASE_URL"],
            "-v",
            "ON_ERROR_STOP=1",
            "-A",
            "-t",
            "-q",
            "-c",
            sql,
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    return result.stdout


def _ensure_schema() -> None:
    """Применить исходную схему в пустой базе контрактного стенда."""
    present = _psql("select count(*) from pg_catalog.pg_class where relname = 'account'").strip()
    if present != "0":
        identity_columns = _psql(
            "select count(*) from information_schema.columns "
            "where table_schema = current_schema() and table_name = 'account' "
            "and (column_name = 'locator_dn' "
            "or (column_name = 'external_id' and is_nullable = 'NO'))"
        ).strip()
        if identity_columns != "2":
            raise RuntimeError("contract database requires the v1 directory identity schema")
        return
    subprocess.run(
        [
            "psql",
            os.environ["URM_API_DATABASE_URL"],
            "-v",
            "ON_ERROR_STOP=1",
            "-q",
            "--single-transaction",
            "-f",
            str(_SCHEMA_SQL),
        ],
        check=True,
        capture_output=True,
        text=True,
    )


@pytest.mark.asyncio
async def test_report_finds_a_never_logged_in_harness_account_only(
    directory: DirectoryFixture,
) -> None:
    _ensure_schema()
    live = await _list_users(
        directory.source,
        directory.password,
        None,
        valid_names=directory.valid_names,
    )
    users = {user.login: user for user in live.users}
    logins = sorted(users)
    assert len(logins) >= _REQUIRED_ACCOUNTS, (
        f"сиды каталога обязаны дать минимум {_REQUIRED_ACCOUNTS} учётки, получено {logins}"
    )
    never_logged_in, recently_logged_in = logins[0], logins[1]

    suffix = uuid4().hex
    source_name = f"harness-dead-accounts-{suffix}"
    source_id = ""
    try:
        source_id = _psql(
            "insert into source (name, kind, config) "
            f"values ('{source_name}', 'directory.ldap', '{{}}'::jsonb) returning id"
        ).strip()
        for login in (never_logged_in, recently_logged_in):
            user = users[login]
            login_literal = login.replace("'", "''")
            locator_literal = user.dn.replace("'", "''")
            # Синхронизация каталога пишет login, display_name и, когда AD его
            # отдаёт, last_login_at. Отчёт читает только атрибут учётной записи.
            last_login = ", 'last_login_at', now()" if login == recently_logged_in else ""
            _psql(
                "insert into account (source_id, external_id, locator_dn, attributes) "
                f"values ('{source_id}'::uuid, '{user.external_id}', '{locator_literal}', "
                f"jsonb_build_object('login', '{login_literal}', "
                f"'display_name', '{login_literal}'{last_login}))"
            )

        count = _psql(
            f"prepare dead_accounts_count as {_COUNT_SQL.read_text()}; "
            f"execute dead_accounts_count('{source_id}'::uuid, true, 90)"
        ).strip()
        assert count == "1", (
            f"ровно одна учётка каталога обязана попасть в отчёт, получено {count!r}: {logins}"
        )

        found = _psql(
            "prepare dead_accounts_list as select login from "
            f"({_LIST_SQL.read_text()}) as dead_accounts order by login; "
            f"execute dead_accounts_list('{source_id}'::uuid, true, 90, 50, 0)"
        )
        flagged = {line.strip() for line in found.splitlines() if line.strip()}

        assert never_logged_in in flagged, (
            f"никогда не входившая учётка {never_logged_in} из harness обязана быть в отчёте: "
            f"{flagged}"
        )
        assert recently_logged_in not in flagged, (
            f"недавно вошедшая учётка {recently_logged_in} не должна попадать в отчёт: {flagged}"
        )
    finally:
        if source_id:
            _psql(f"delete from account where source_id = '{source_id}'::uuid")
            _psql(f"delete from source where name = '{source_name}'")
