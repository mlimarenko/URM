"""Activity отчёта о запуске воркфлоу в API (``POST /internal/runs``).

Отдельно от ``sync.py``: эта activity связывает конфигурацию процесса с
единственным вызовом ``internal_api.report_run`` и не делит с синхронизацией
ни одной другой ответственности. Ошибка отчёта — не ошибка прогона: воркфлоу
ловит её и логирует (``workflows.SyncSource.run``).
"""

from __future__ import annotations

from dataclasses import dataclass

from temporalio import activity

from urm_worker.config import WorkerConfig
from urm_worker.internal_api import report_run, report_run_steps
from urm_worker.run_contract import (
    REPORT_RUN_ACTIVITY,
    REPORT_RUN_STEPS_ACTIVITY,
    RunReport,
    RunStepsReport,
)


@dataclass(frozen=True)
class RunReportingActivities:
    """Activity отчёта, связанная с конфигурацией процесса.

    Адрес API и внутренний токен приходят из конфигурации, а не из аргументов
    воркфлоу: они не должны попадать в историю воркфлоу — тот же принцип, что
    у ``sync.SyncActivities``.
    """

    config: WorkerConfig

    def _internal_token(self) -> str:
        token = self.config.internal_token
        if token is None:
            message = "отчёт о запуске требует URM_INTERNAL_WORKER_TOKEN"
            raise RuntimeError(message)
        return token

    @activity.defn(name=REPORT_RUN_ACTIVITY)
    async def report_run(self, report: RunReport) -> None:
        """Отправить состояние запуска в ``POST /internal/runs`` (идемпотентный
        upsert по ``temporal_run_id``).

        Ошибка сети или ответа вне 2xx уходит наверх: воркфлоу ловит её и
        логирует, потому что отчёт — телеметрия, а не шаг прогона.
        """
        await report_run(
            report,
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )

    @activity.defn(name=REPORT_RUN_STEPS_ACTIVITY)
    async def report_run_steps(self, report: RunStepsReport) -> None:
        """Отправить шаги запуска через canonical journal open/close.
        Стадия несёт явный ``node_id``; подпись не заменяет идентичность.

        Ошибка сети или ответа вне 2xx уходит наверх: воркфлоу ловит её и
        логирует — шаги, как и сам отчёт о запуске, лишь телеметрия.
        """
        await report_run_steps(
            report,
            api_url=str(self.config.api_url),
            internal_token=self._internal_token(),
        )
