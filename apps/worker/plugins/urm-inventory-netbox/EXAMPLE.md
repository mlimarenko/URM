# Пример: NetBox inventory provider

Это доверенный частный адаптер для NetBox >= 4.5, а не сервер или отдельный SDK.
Нужны HTTPS origin и v2 API token с правом чтения устройств. Храните токен в
хранилище секретов URM; в конфигурации укажите существующее имя секрета,
а не значение токена или транспортную ссылку workflow:

```json
{"endpoint":"https://netbox.example.org","token_ref":"netbox-api-token"}
```

Выберите один способ установки: из каталога `apps/worker` установите пакет в
существующее окружение worker командой
`uv pip install --python /path/to/worker-venv/bin/python ./plugins/urm-inventory-netbox`.
Для установки из wheel выполните `uv build ./plugins/urm-inventory-netbox` и
установите полученный `urm_inventory_netbox-*.whl` в то же окружение. Перезапустите worker:
loader обнаруживает `urm.plugins` entry point и фиксирует content digest.
После изменения пакета нужен новый перезапуск и обновление закреплённого
digest. Монтирование исходников в `/opt/urm/plugins` для этого примера не
используется: это второй путь установки того же кода.

В этом репозитории пакет подключён dev-группой `apps/worker` (editable), поэтому
`uv sync` и `uv run pytest` видят его как установленный дистрибутив, а
продуктовый образ (`uv sync --no-dev`) его не содержит.

Пример вызова из доверенного Python-кода worker с существующим резолвером.
Передайте `ResourceProviderPin` с package, kind, content digest и resource spec
из принятого claim, а не из повторного поиска текущего провайдера:

```python
from uuid import UUID
from urm_worker.plugins import ActionContext
from urm_worker.plugins.loader import ResourceProviderPin
from urm_worker.plugins.resources import ResourceListRequest, dispatch_resource_read


async def read_devices(secret_resolver, pin: ResourceProviderPin):
    return await dispatch_resource_read(
        pin=pin,
        ctx=ActionContext(secret_resolver=secret_resolver),
        config={"endpoint": "https://netbox.example.org", "token_ref": "netbox-api-token"},
        request=ResourceListRequest(
            source_id=UUID("00000000-0000-0000-0000-000000000001"), resource_type="device", limit=50
        ),
    )
```

[Публичный SDK ресурсов версии 1](../../../../docs/ru/resources.md) определяет
pagination и ошибки. `device.id` — неизменяемый числовой ID NetBox, представленный
строкой; `name`, `serial`, `asset_tag`, `status.value` — публичная проекция.
Отсутствующие поля отмечены как unavailable. Одна страница — один GET с ordering=id;
native next URL не исполняется. Поиск не поддерживается.
NetBox REST: https://netboxlabs.com/docs/netbox/integrations/rest-api/.

## Создание устройства

Для создания оператор должен явно задать `allow_writes: true` в конфигурации
источника и выдать права `sources.manage` и `runs.start`. Право descriptor -
`sources.manage`; дополнительно нужны явные grants для source, типа `device`,
target collection create и всех трех атрибутов, без admin wildcard. Токен NetBox должен
иметь право добавления устройств. Эти проверки не заменяются descriptor или
провайдером; общий API policy owner проверяет grants при плане и исполнении.

Вход действия графа `resource.plan` - `ResourceOperationIntent`:

```json
{
  "target": {"kind": "collection", "ref": {"source_id": "00000000-0000-0000-0000-000000000001", "resource_type": "device"}},
  "operation": "create",
  "required_guarantee": "create",
  "values": {
    "device_type_id": {"kind": "integer", "value": 11},
    "role_id": {"kind": "integer", "value": 12},
    "site_id": {"kind": "integer", "value": 13}
  },
  "secret_refs": {},
  "version": null
}
```

Ключи атрибутов и `kind` остаются литералами; `secret_refs` допускает только
ссылки на секреты и для этого намерения пуст. После `resource.plan` и при
необходимости согласования передайте полученный `operation_id` в `resource.execute`.
Планировщик формирует запрос с `required_guarantee: create` без version и
expectations в preconditions. Иная гарантия или лишние preconditions отвергаются.

ID ссылаются на существующие NetBox device type, role и site. Адаптер передаёт
их числовыми `device_type`, `role`, `site` в POST `/api/dcim/devices/` и
возвращает фактический ID ответа 201. Создание устройства может создать компоненты
из шаблонов типа. Идентичность и значения ответа проверяются; неизвестные поля
не выдаются. Имя нового устройства можно задать позднее вне этого примера.

Вызывайте операцию только через общий managed owner и `resource.execute` с
`operation_id`, а не как обычное graph action или undo. Создание `unsafe`:
нативной идемпотентности здесь нет, автоматический повтор не разрешён. Потерянный
ответ, серверная ошибка или некорректный ответ 201 означают `effect_unknown`,
требуют ручной проверки NetBox и не доказывают отсутствие эффекта. Изменение и
удаление объектов не объявлены: атомарный version precondition не подтверждён.
См. [NetBox DeviceSerializer v4.5.0](https://github.com/netbox-community/netbox/blob/v4.5.0/netbox/dcim/api/serializers_/devices.py)
и [документацию устройств](https://netboxlabs.com/docs/netbox/models/dcim/device/).
