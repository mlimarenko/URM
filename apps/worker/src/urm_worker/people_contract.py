"""Контракт жизненного цикла создания учёток: имена и модели, общие для
воркфлоу ``urm.people-create`` и его activities.

Отдельный модуль по той же причине, что ``grant_contract`` и ``sync_contract``:
sandbox воркфлоу переимпортирует модуль, в котором объявлен воркфлоу, и
запрещает недетерминированные модули — ``httpx`` туда попадает. Здесь только
``pydantic`` и ``datetime``, а сеть живёт в ``people_lifecycle.py``.
"""

from __future__ import annotations

from datetime import timedelta
from typing import Literal
from uuid import UUID

from pydantic import BaseModel, ConfigDict, Field, field_validator

#: Имя воркфлоу и значение колонки ``run.workflow_type``.
PEOPLE_CREATE_WORKFLOW = "urm.people-create"

#: Идентификатор единственного curated-расписания создания учёток.
PEOPLE_CREATE_SCHEDULE_ID = "urm-people-create"

#: Как часто воркфлоу просыпается. Заявка на создание — не мгновенная реакция,
#: но и не суточное окно: полминуты хватает, чтобы очередь не копилась.
DEFAULT_PEOPLE_CREATE_INTERVAL = timedelta(seconds=30)

APPLY_PENDING_PEOPLE_CREATES_ACTIVITY = "urm.apply-pending-people-creates"

#: Состояние заявки на создание после отчёта. ``pending`` возвращается, пока
#: API не сменил состояние по отчёту.
PersonCreateState = Literal["created", "failed", "pending"]


class PendingPersonCreate(BaseModel):
    """Only the persisted request identifier crosses the worker boundary."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    request_id: str = Field(strict=True)

    @field_validator("request_id")
    @classmethod
    def canonical_id(cls, value: str) -> str:
        try:
            parsed = UUID(value)
        except ValueError as exc:
            raise ValueError("request_id must be a canonical UUID") from exc
        if parsed.int == 0 or str(parsed) != value:
            raise ValueError("request_id must be a canonical UUID")
        return value


class PersonCreateReport(BaseModel):
    """Ответ API на отчёт ``POST /internal/people/{id}/create-result``: заявка и
    её состояние после применения."""

    model_config = ConfigDict(extra="forbid", hide_input_in_errors=True)
    request_id: str
    state: PersonCreateState
