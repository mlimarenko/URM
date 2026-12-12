"""Контракт отключения человека: имена и модели, общие для воркфлоу
``urm.person-offboarding``, разбора ``urm.drain-offboarding`` и их activities.

Отдельный модуль по той же причине, что ``people_contract`` и
``template_contract``: sandbox воркфлоу переимпортирует модуль, в котором
объявлен воркфлоу, и запрещает недетерминированные модули — ``httpx`` туда
попадает. Здесь только ``pydantic`` и ``datetime``, а сеть живёт в
``person_offboarding.py``.
"""

from __future__ import annotations

from datetime import timedelta
from typing import Any

from pydantic import BaseModel, ConfigDict, Field

#: Имя воркфлоу одного отключения — одновременно значение
#: ``run.workflow_type``.
PERSON_OFFBOARDING_WORKFLOW = "urm.person-offboarding"

#: Имя короткого расписания, которое разбирает непогашенные заявки на
#: отключение.
DRAIN_OFFBOARDING_WORKFLOW = "urm.drain-offboarding"

#: Идентификатор расписания разбора заявок — фиксирован, как у расписаний
#: синхронизации, жизненного цикла доступов и создания учёток.
DRAIN_OFFBOARDING_SCHEDULE_ID = "urm-person-offboarding-drain"

#: Заявку оставляет оператор, и он ждёт отклика: полминуты — как у заявок
#: синхронизации и создания учёток.
DEFAULT_OFFBOARDING_DRAIN_INTERVAL = timedelta(seconds=30)

#: Activities отключения. Разбор заявок делает одна activity целиком; проверка
#: доступов, выключение ящиков и отчёт об исходе названы отдельно, чтобы каждый
#: шаг прогона имел собственное имя.
LIST_PENDING_OFFBOARDINGS_ACTIVITY = "urm.list-pending-offboardings"
MARK_OFFBOARDING_STARTED_ACTIVITY = "urm.mark-offboarding-started"
CHECK_OFFBOARDING_ACCESS_ACTIVITY = "urm.check-offboarding-access"
DISABLE_OFFBOARDING_MAILBOXES_ACTIVITY = "urm.disable-offboarding-mailboxes"
REPORT_OFFBOARDING_RESULT_ACTIVITY = "urm.report-offboarding-result"
APPLY_PENDING_OFFBOARDINGS_ACTIVITY = "urm.apply-pending-offboardings"

#: Действие плагина, которым выключается ящик. Само действие живёт в плагине;
#: здесь только имя, по которому оно ищется в реестре.
MAIL_SET_ENABLED_ACTION = "mail.set_enabled"

#: Вид источника, ящики которого умеет выключать действие выше. Ящик другого
#: вида отключение не трогает: у него может не быть понятия «выключен».
MAIL_STALWART_KIND = "mail.stalwart"

#: Имена шагов прогона, в порядке выполнения.
CHECK_ACCESS_STEP = "check-access"
DISABLE_MAILBOXES_STEP = "disable-mailboxes"


class PendingOffboarding(BaseModel):
    """Одна заявка из ``GET /internal/offboarding/pending`` — зеркало ответа
    API поле в поле.

    ``source_id`` может отсутствовать: у человека без источника в прогон всё
    равно надо отчитаться, а ``run.source_id`` nullable. ``reason`` — то, что
    оператор написал при отключении, и оно не участвует в работе воркера.
    """

    request_id: str
    person_id: str
    display_name: str
    source_id: str | None = None
    reason: str | None = None


class OffboardingMailbox(BaseModel):
    """Почтовый ящик человека из ``GET /internal/offboarding/{id}/mailboxes``.

    ``source_config`` — полная конфигурация источника со ссылками на секреты,
    не значениями: действие плагина разрешает секрет само через ``ctx.secret``.
    """

    address: str
    enabled: bool
    source_id: str
    source_kind: str
    source_config: dict[str, Any]


class AccessClosureResult(BaseModel):
    """Read-only ``GET /internal/offboarding/{id}/access-closure`` receipt."""

    model_config = ConfigDict(extra="forbid", strict=True, hide_input_in_errors=True)

    closed: bool


class DisableMailboxesResult(BaseModel):
    """Итог выключения ящиков одного человека.

    ``total`` — сколько ящиков подлежало выключению (включённые
    ``mail.stalwart``), ``remaining`` — адреса, которые остались включёнными:
    сбой одного ящика не отменяет остальные и не глотается, а едет наверх в
    ``detail`` шага и в итог заявки.
    """

    disabled: int = 0
    total: int = 0
    remaining: list[str] = Field(default_factory=list)

    def detail(self) -> str:
        """Сводка шага: ``disabled N of M mailbox(es)`` и остаток, если он есть.

        Остаток — адреса, а не текст ошибки: он называет, что осталось сделать
        человеку, а не что ответила чужая система.
        """
        text = f"disabled {self.disabled} of {self.total} mailbox(es)"
        if not self.remaining:
            return text
        return f"{text}; remaining: {', '.join(self.remaining)}"


class OffboardingResult(BaseModel):
    """Терминальный итог одной заявки: он же тело
    ``POST /internal/offboarding/{id}/result`` (``{ok, error}``).

    ``error`` заполняется только при сбое; он несёт текст чужой системы и
    должен называть, что сделано и что осталось.
    """

    request_id: str
    ok: bool
    error: str | None = None


class DrainOffboardingResult(BaseModel):
    """Итог одного разбора заявок: сколько воркфлоу стартовало, сколько уже
    было запущено и сколько не поднялось. Сбой одной заявки не останавливает
    остальные — он виден в счётчике и в логе."""

    started: int = 0
    already_started: int = 0
    failed: int = 0
