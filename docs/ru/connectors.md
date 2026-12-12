[Docs](README.md) · [English](../en/connectors.md)

# Создание коннектора

Коннектор - доверенный Python-код внутри worker, не песочница. `Provider`
объявляет вид источника и схему его конфигурации; действие графа - отдельный
обработчик со своими входами и выходами. Источник связывается с действием через
его вход `source`. Фасеты ресурсов реализуют типизированный контракт
ресурсов и не являются обычными действиями графа. `ctx.run_tool` запускает
внешнюю программу с журналированием и редактированием секретов средствами worker,
а не регистрирует провайдера. См. [ресурсы](resources.md) и
[провайдеры](providers.md).

## Отдельный пакет

Создайте `pyproject.toml`:

```toml
[project]
name = "urm-status-example"
version = "0.1.0"
requires-python = ">=3.13,<3.14"
dependencies = ["httpx>=0.28", "pydantic>=2"]

[project.entry-points."urm.plugins"]
status_example = "status_example.plugin"

[build-system]
requires = ["hatchling"]
build-backend = "hatchling.build"

[tool.hatch.build.targets.wheel]
packages = ["src/status_example"]
```

Создайте пустой `src/status_example/__init__.py` и
`src/status_example/plugin.py`:

```python
import httpx
from typing import Self
from pydantic import BaseModel, ConfigDict, Field, HttpUrl, model_validator
from urm_worker.plugins import ActionContext, Capabilities, Provider, SecretRef, action


class StatusConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")
    endpoint: HttpUrl
    token_ref: SecretRef

    @model_validator(mode="after")
    def secure_endpoint(self) -> Self:
        url = self.endpoint
        if url.scheme != "https" or url.username or url.password or url.query or url.fragment:
            raise ValueError("endpoint must be HTTPS without credentials, query or fragment")
        return self


class StatusProvider(Provider):
    kind = "example.status"
    config_schema = StatusConfig

    def capabilities(self) -> Capabilities:
        return Capabilities(actions=("example.status_read",))


class StatusInput(BaseModel):
    model_config = ConfigDict(extra="forbid")
    source: StatusConfig


class StatusOutput(BaseModel):
    status_code: int = Field(ge=100, le=599)


@action("example.status_read", inputs=StatusInput, outputs=StatusOutput,
        example_output={"status_code": 200})
async def status_read(ctx: ActionContext, inp: StatusInput) -> StatusOutput:
    token = await ctx.secret(inp.source.token_ref)
    async with httpx.AsyncClient(timeout=5.0, follow_redirects=False) as client:
        async with client.stream(
            "GET", str(inp.source.endpoint),
            headers={"Authorization": f"Bearer {token.get_secret_value()}"},
        ) as response:
            return StatusOutput(status_code=response.status_code)
```

Пример читает код ответа без загрузки его тела. Ограничьте права на настройку
источников, изменение и публикацию процессов и настройте сетевую политику
исходящих соединений. Используйте подконтрольный адрес; не помещайте учетные
данные в URL и не записывайте токен в журнал. Адаптируйте обработку ответа и
ошибок под свой сервис. `example_output` - результат пробного прогона, а не
проверка соединения.

## Установка и использование

1. Выполните `uv build` в каталоге пакета. Установите wheel с зависимостями в
   **существующее Python-окружение worker**, например:
   `uv pip install --python /path/to/worker-venv/bin/python dist/urm_status_example-0.1.0-py3-none-any.whl`.
   Для контейнера соберите производный образ worker с установкой wheel в его
   окружение и разверните этот образ. Повторите установку на каждом worker,
   исполняющем процесс.
2. Перезапустите worker. Загрузчик обнаружит `urm.plugins`, вычислит content
   digest пакета и зарегистрирует манифест в API. Убедитесь, что провайдер и
   `example.status_read` появились в каталогах источников и действий. Загрузчик
   поддерживает и смонтированные исходники, но здесь используется установленный
   пакет с entry point.
3. Создайте токен в хранилище секретов URM. В диалоге источника выберите
   `example.status` и введите, например,
   `{"endpoint":"https://service.example.org/status","token_ref":"status-token"}`.
   В конфигурации источника указывается **имя** секрета, а не его значение.
   При сохранении API проверяет конфигурацию по схеме провайдера; эта проверка
   не доказывает доступность внешнего сервиса.
4. Добавьте в форму запуска строковое поле `status_source` с
   `"x-urm-source-kind": "example.status"`. В редакторе процесса добавьте
   `example.status_read` и свяжите его вход `source` с
   `{{ form.status_source }}`. Выбор показывает имена источников, но передает
   UUID выбранного источника, а не имя. Перед вызовом действия worker получает по
   UUID конфигурацию источника, а обработчик разрешает ссылку на секрет через
   `ctx.secret`. Не собирайте конфигурацию в графе. Опубликуйте процесс и
   запустите от имени уполномоченного пользователя.

Публикация закрепляет схемы действия, пакет и digest. После изменения кода
перезапустите worker и заново опубликуйте процесс с новым digest; существующие
запуски сохраняют исходные привязки. Для неизмененного опубликованного графа
нужно явно обновить привязки через предварительный просмотр публикации:
см. [правила публикации](workflows.md). Если файлы изменились без перезапуска,
загрузчик не выдаст устаревшее действие под новой идентичностью.
