"""Контракт отключения человека: воркфлоу выключает почтовые ящики ровно
действием ``mail.set_enabled`` с ``enabled=False`` после read-only проверки
закрытия доступа, без нового пути записи в каталог.

Живой Stalwart здесь не поднимается: реестр действий и транспорт API
подменяются записывающими заглушками, поэтому набор проверяет именно контракт
вызова — имя действия и вход, — а живой почтовый стенд проверяет контрактный
набор ``mail.stalwart`` (``make harness-up``).
"""

from __future__ import annotations

from typing import Any

import pytest

from urm_worker import person_offboarding as offboarding_module
from urm_worker.config import WorkerConfig
from urm_worker.person_offboarding import PersonOffboardingActivities
from urm_worker.person_offboarding_contract import (
    MAIL_SET_ENABLED_ACTION,
    MAIL_STALWART_KIND,
    AccessClosureResult,
    OffboardingMailbox,
)

_TOKEN = "token"
_REQUEST_ID = "11111111-1111-4111-8111-111111111111"
_SOURCE_CONFIG: dict[str, Any] = {
    "base_url": "http://stalwart",
    "admin_username": "admin",
    "admin_password_ref": "mail.admin",
}


def _mailbox(address: str) -> OffboardingMailbox:
    return OffboardingMailbox(
        address=address,
        enabled=True,
        source_id="22222222-2222-4222-8222-222222222222",
        source_kind=MAIL_STALWART_KIND,
        source_config=_SOURCE_CONFIG,
    )


class _RecordingAction:
    """Записывает имя действия и сырой вход каждого вызова ``invoke``."""

    def __init__(self, invoked: list[tuple[str, dict[str, Any]]], name: str) -> None:
        self._invoked = invoked
        self._name = name

    async def invoke(self, _ctx: object, raw_input: dict[str, Any]) -> dict[str, Any]:
        self._invoked.append((self._name, raw_input))
        return {
            "id": "1",
            "address": str(raw_input["address"]),
            "enabled": raw_input["enabled"],
            "quota_bytes": None,
            "used_bytes": None,
        }


def _activities(monkeypatch: pytest.MonkeyPatch) -> PersonOffboardingActivities:
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", _TOKEN)
    return PersonOffboardingActivities(config=WorkerConfig(health_listen="127.0.0.1:0"))


@pytest.mark.asyncio(loop_scope="session")
async def test_mailboxes_are_disabled_through_mail_set_enabled_with_false(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Каждый включённый ящик выключается ровно ``mail.set_enabled`` с
    ``enabled=False``; вход несёт ссылки на секреты из ``source_config``
    источника, а не значения."""
    invoked: list[tuple[str, dict[str, Any]]] = []
    addresses = ["a@example.org", "b@example.org"]

    async def load(_request_id: str, **_kwargs: object) -> list[OffboardingMailbox]:
        return [_mailbox(address) for address in addresses]

    monkeypatch.setattr(offboarding_module, "load_offboarding_mailboxes", load)
    monkeypatch.setattr(
        offboarding_module,
        "find_action",
        lambda name: _RecordingAction(invoked, name),
    )

    result = await _activities(monkeypatch).disable_mailboxes(_REQUEST_ID)

    assert result.disabled == len(addresses)
    assert invoked == [
        (
            MAIL_SET_ENABLED_ACTION,
            {"source": _SOURCE_CONFIG, "address": address, "enabled": False},
        )
        for address in addresses
    ]
    assert {name for name, _raw in invoked} == {MAIL_SET_ENABLED_ACTION}


@pytest.mark.asyncio(loop_scope="session")
async def test_access_closure_does_not_call_a_directory_or_process_action(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The closure activity only reads; the explicit process owns revocation."""
    calls: list[str] = []

    async def check(request_id: str, **_kwargs: object) -> AccessClosureResult:
        calls.append(request_id)
        return AccessClosureResult(closed=True)

    def forbidden(_name: str) -> object:
        message = "access closure must not invoke a directory or process action"
        raise AssertionError(message)

    monkeypatch.setattr(offboarding_module, "check_offboarding_access", check)
    monkeypatch.setattr(offboarding_module, "find_action", forbidden)

    await _activities(monkeypatch).check_access(_REQUEST_ID)
    assert calls == [_REQUEST_ID]
