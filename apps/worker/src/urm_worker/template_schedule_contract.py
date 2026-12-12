"""Контракт расписаний шаблона: имена и модели, общие для воркфлоу и activities.

Отдельный модуль по той же причине, что ``sync_contract`` и
``template_contract``: sandbox воркфлоу переимпортирует модуль, в котором
объявлен воркфлоу, и запрещает недетерминированные модули. Здесь только
константы, ``datetime`` и pydantic-модели — сеть живёт в
``template_schedules.py``, который sandbox не трогает.
"""

from __future__ import annotations

from datetime import timedelta

from pydantic import BaseModel

#: Воркфлоу одного запуска по расписанию: ставит в API заявку на прогон
#: шаблона и завершается. Длинный прогон поднимает обычный разбор заявок.
TEMPLATE_SCHEDULE_WORKFLOW = "urm.run-scheduled-template"

#: Воркфлоу сверки расписаний шаблона с определениями API.
RECONCILE_TEMPLATE_SCHEDULES_WORKFLOW = "urm.reconcile-template-schedules"

#: Префикс идентификаторов расписаний, которыми владеет сверка. Позволяет
#: отличить своё расписание от чужого без внешнего реестра. Служебное
#: расписание сверки под префикс не попадает и пропускается явно.
TEMPLATE_SCHEDULE_ID_PREFIX = "urm-template-schedule-"

#: Идентификатор единственного расписания сверки — фиксирован, как у
#: расписаний синхронизации и заявок. Не начинается с
#: ``TEMPLATE_SCHEDULE_ID_PREFIX`` (после «schedule» идёт «s», не «-»).
TEMPLATE_SCHEDULE_RECONCILE_SCHEDULE_ID = "urm-template-schedules-reconcile"

#: Тридцать секунд — настолько быстро заведённое или выключенное расписание
#: доезжает до Temporal: оператор ждёт отклика на своё действие.
DEFAULT_TEMPLATE_SCHEDULE_RECONCILE_INTERVAL = timedelta(seconds=30)

#: Activity, ставящая заявку на прогон шаблона по тику расписания.
REQUEST_SCHEDULED_TEMPLATE_RUN_ACTIVITY = "request_scheduled_template_run"

#: Activity сверки расписаний шаблона: клиент Temporal берётся у воркера
#: (``activity.client()``), а сам воркфлоу остаётся детерминированным.
APPLY_TEMPLATE_SCHEDULE_RECONCILE_ACTIVITY = "apply_template_schedule_reconcile"


class TemplateScheduleRecord(BaseModel):
    """Одно определение расписания из ``GET /internal/template-schedules`` —
    зеркало ответа API поле в поле. ``every_seconds`` — интервал в секундах,
    ``enabled`` — источник правды о паузе."""

    id: str
    template_name: str
    every_seconds: int
    enabled: bool


class ScheduledTemplateRunRequest(BaseModel):
    """Вход activity запуска по расписанию: какой шаблон запускать и с каким
    ``fire_key``. ``fire_key`` — run id воркфлоу, стабильный между повторами
    activity внутри одного исполнения, поэтому повторная activity не ставит
    вторую заявку."""

    schedule_id: str
    fire_key: str


class TemplateScheduleReconcileResult(BaseModel):
    """Итог одной сверки расписаний шаблона. Сбой одного расписания не
    останавливает остальные — он виден в ``failed`` и в логе."""

    created: int = 0
    updated: int = 0
    paused: int = 0
    unpaused: int = 0
    deleted: int = 0
    failed: int = 0
