[Docs](README.md) · [English](../en/resources.md)

# Ресурсы источников

Ресурсный фасет расширяет существующий SDK провайдеров, а не заводит второй
SDK. Схемы и адаптерный интерфейс — в
`apps/worker/src/urm_worker/plugins/resources.py`; провайдер обнаруживается
через entry point `urm.plugins`. API хранит манифест и управляет запуском,
внешнюю систему вызывает только worker, типы интерфейса приходят из OpenAPI
Rust API. Поддержка конкретных операций встроенными провайдерами —
[Провайдеры](providers.md).

Descriptor не подтверждает ни доступность источника, ни права оператора.
`Provider.resources = None` — штатное отсутствие фасета, а не переход на
синхронизированный снимок.

## Версия wire-контракта

`ResourceProviderSpec.version` — целое `1`; другая версия отвергается. Модели
импортируются из `urm_worker.plugins.resources`, базовый провайдер — из
`urm_worker.plugins.Provider`.

| Символ | Содержит |
| --- | --- |
| `ResourceProviderSpec` | `version`, `probe`, `types` |
| `ResourceTypeSpec` | `name`, `title`, `identity_attribute`, `read`, `attributes`, `operations` |
| `ResourceAttributeSpec` | `name`, `value_type`, `mutation_class`, `mutable`, `nullable`, `visibility` |
| `ResourceOperationSpec` | `action`, `permission`, `target`, `effect`, `idempotency`, `guarantee`, `managed_by`, каналы записи, `destination` |
| `ResourceRef` | `source_id`, `resource_type`, `external_id` |
| `ResourceOperationRequest` | `target`, `operation`, `required_guarantee`, `values`, `preconditions` |
| `ResourceOperationResult` | `applied` или `unchanged`, `resource`, `changed_attributes` |
| `ResourceError` | безопасный код, `retryable`, `effect: not_applied` или `unknown` |

Loader и API проверяют descriptor до регистрации: уникальность имен, ссылки
операций на существующие mutable-атрибуты, форму identity-атрибута. Имя
операции ссылается на единственное существующее действие `@action`; входные и
выходные схемы берутся у него, а не копируются в resource manifest.

## Чтение

Провайдер объявляет возможности `list`, `get` и `search`; `search` требует
`list`. Методы `resource_list`, `resource_get` и `resource_probe` получают
`ActionContext`, уже проверенную конфигурацию и типизированный запрос.
Объявленная возможность без переопределенного async-метода отвергается
loader'ом; по умолчанию методы отвечают `unsupported`.

`query` — буквальный текст до 512 символов, не LDAP-фильтр, SQL или DN: адаптер
экранирует его по правилам backend. `cursor` непрозрачен, привязан к
source/type/query, а недействительный курсор дает `invalid_cursor`, а не первую
страницу. `limit` — от 1 до 200, по умолчанию 50. Пустая успешная страница
означает наблюденное отсутствие объектов, а не таймаут. Живое чтение требует
`freshness.origin = live`; снимок синхронизации выдается отдельно с
`origin = snapshot` и своим временем наблюдения.

HTTP-чтение идет через ticket: `POST /api/sources/{name}/resources/read`
возвращает 202, `GET /api/sources/{name}/resources/reads/{id}` — тот же ticket.
Право — `sources.manage`, ticket доступен только создавшему его principal.
Статусы — `queued`, `running`, `succeeded`, `failed`; результат есть только у
`succeeded`, и пустой список не подменяет ошибку или истечение ticket.

## Идентичность объекта

`ResourceRef` — это `source_id`, `resource_type` и непрозрачный `external_id`,
который backend никогда не меняет. `identity_attribute` объявлен публичным,
неизменяемым, ненулевым и `protected`. Rename и move не меняют `ResourceRef`;
DN, username и путь остаются изменяемыми атрибутами, а не ключами. Get и
результат операции сверяют точный ref: placeholder ID, DN вместо ID и nullable
external ID отвергаются. Ответ с чужим source/type или external ID не
принимается.

## Операции и гарантии

`target` — существующий `object` или `collection`; для create нужен
`collection` и `effect: create`, для остальных операций — `object`. Гарантия
объявлена в descriptor и обязана совпасть с `required_guarantee` запроса.

| Гарантия | Что подтверждает | Границы |
| --- | --- | --- |
| `backend_atomic` | нативную условную запись по версии | нужна version; без нее план запрещен |
| `observed_write` | живое чтение identity и версии перед эффектом | нужна version и `allow_observed_writes`; не CAS; гонка с внешним писателем возможна |
| `observed_precondition` | сравнение закрепленных публичных ожиданий с live-состоянием | не CAS; version — дополнительное наблюдение; secret-каналы запрещены |
| `create` | создание на collection target с ID от backend | нет preconditions, version и external ID; без подтвержденного `ResourceObject` исход неизвестен |
| `read_only` | только чтение | нет изменяемых атрибутов |
| `access_owner` | членство исполняет access owner | только `effect: access` и canonical `access.grant/adopt/renew/revoke` |

`effect` принимает `read`, `write`, `create`, `access`, `destructive`;
`idempotency` — `safe`, `provider_key`, `unsafe`. Разрушающий descriptor
допустим только для object-цели у resource owner с `backend_atomic` или
`observed_write`, без атрибутов и каналов записи: backend обязан уметь условное
удаление по неизменяемой идентичности и точной версии, иначе операция не
объявляется. Create не обещает откат созданного ресурса.

Обычная запись меняет только ordinary public атрибуты. Пароль идет отдельным
каналом `secret_attributes`, состояние доступа (`enabled`, `locked`) — каналом
`security_attributes` с `mutation_class: security`; каналы не пересекаются и не
заменяются generic write. Write-операция, объявившая writable-имена, требует
хотя бы одно переданное значение; значение, равное наблюденному, считается
переданным.
`supported_operations` объекта — доступное подмножество descriptor, но не права
оператора.

## Один владелец плана и исполнения

Ручная операция и процесс идут через одного владельца управляемых операций
(managed operation owner) существующего run runtime. Процесс передает намерение
узлом `resource.plan`, при необходимости проходит согласование и вызывает
`resource.execute`. SDK не предоставляет отдельной функции, которая обходила бы
этого владельца и писала ресурс напрямую.

`resource.plan` принимает `ResourceOperationIntent`: `target`, `operation`,
`required_guarantee`, типизированные `values` (например,
`{"kind":"string","value":"{{ form.display_name }}"}`), непрозрачные
`secret_refs` и `version`. `{"kind":"observe"}` закрепляет версию первого
принятого Get, `{"kind":"exact"}` требует точного совпадения и не заменяется
более свежим токеном; collection create использует `null`.

API связывает intent с реальным run и журнальным шагом, заранее выдает operation
ID и read ticket, а существующий read drain выполняет Get. Повтор
`resource.plan` возвращает тот же `{operation_id, plan}`; новое посещение узла в
цикле — отдельное намерение. `resource.execute` принимает только `operation_id`
сохраненной операции, обращается к тому же owner, что и ручной запуск, и
возвращает сохраненный результат, а не делает новый поиск объекта.

План графа исполняется только своим run: постановка через HTTP не обходит его
согласование. Первая привязка execution step неизменяема. Сырые действия
провайдера с `ResourceActionInput` помечены `x-urm-resource-action` и не
допускаются как обычные action или undo графа; worker отвергает такой вызов вне
`resource.execute`.

## Права: grants и capabilities

`permission` и `attributes` descriptor — вход политики API, а не разрешение.
Итоговое решение учитывает оператора, source, тип, объект, операцию и
изменяемые поля. План требует `sources.manage`, объявленный permission,
`allow_writes = true` в конфигурации источника и явный scope grant; исполнение
дополнительно требует `runs.start`. Права, source revision и pins
перепроверяются при выдаче effect lease, в том числе для вызова из процесса.

Grant на target хранит точные external IDs для object и пустой список для
collection; `attributes` сужает изменяемые поля. Неявного wildcard для
администратора нет: пустой object-список не разрешает все объекты. Capability
провайдера не выдает право: `capabilities().actions` перечисляет собственные
`@action` пакета, а `supported_operations` объекта показывает лишь доступное
подмножество операций.

## Destination

Перемещение получает типизированный `destination: {"parent": ResourceRef,
"name": ...}` в intent, запросе и плане. `parent` — неизменяемая идентичность
контейнера, не DN, путь или имя. `destination: required` — объявление арности:
без него запрос с destination отвергается, с ним destination обязателен.
Допустим только object target с `effect: write` у resource owner; parent обязан
быть в том же source и не совпадать с target.
Провайдер обязан защитить parent по неизменяемой идентичности в том же эффекте;
проверка родителя чтением с последующим `ModifyDN` по DN этому не соответствует,
потому что между проверкой и операцией DN может указывать на другой объект.
Observed-вариант сохраняет `external_writer_race` и не превращает эту проверку в
атомарную защиту parent.

Перемещение требует собственного destination-grant на точную идентичность
родителя; target-grant исходного объекта его не заменяет. Одно правило покрывает
ровно одну комбинацию «тип объекта, операция, тип контейнера», не расширяется на
другие операции и типы, а контейнер должен быть объявлен в том же provider spec
с `read.get`. `destination_effect: operational_metadata` допустим только при
`destination: required`: backend меняет служебные метки контейнера, публичные
атрибуты parent не меняются, и план помечает такую операцию typed limitation
`destination_parent_metadata`.

## Секреты

В запросе операции допустимы только непрозрачные ссылки `secret://...`,
разрешаемые через `ctx.secret`. Открытое значение не попадает в intent,
`values`, план, diff, историю или результат; публичная проекция ticket заменяет
secret/redacted поля на `null`, и такой запрос нельзя повторно исполнить.

Секреты конфигурации источника выбирает не оператор: принимаются только поля
закрепленной `config_schema` с `"format": "urm-secret-ref"`, и значение — raw
имя секрета, а не `secret://` URI. Строки в полях без маркера остаются
литералами и прав не дают. Глобальный секрет без владельца, выбранный
вызывающим, требует `secrets.manage` на допуске и повторно на claim; секрет,
созданный формой запуска, разрешен без этого права только при совпадении
`payload_owner_request_id` с текущим run, а person-create сохраняет приватную
привязку к исходному запросу.

## Закрепления и сохранность payload

В момент планирования закрепляются source revision, package и content digest
провайдера, descriptor, action pin и wrapper pin. Принятые requester, source,
target, request, idempotency key, observation, безопасный план и pins
неизменяемы. Состояния `planned`, `queued`, `running` и `unknown` не разрешают
очистку payload; истечение effect lease означает unknown, а не доказанное
отсутствие записи.

Повтор с заменой плана допустим только после доказанного non-applied
retryable-отказа: актор, target, operation, guarantee, values и descriptor
совпадают, source revision, provider digest и action pins тоже. Новое
наблюдение может обновить предусловия. Смена backend или реализации retry не
является, а unknown замену запрещает.

## Неопределенный исход и повтор

Внешний эффект допускается один раз по effect lease. Цель читается перед
записью не дольше 10 секунд, mutation вызывается не дольше 60; истекшая
двухминутная lease переходит в `unknown` и не возвращается в очередь. Queued
операция без lease после двух минут без прогресса становится `failed` с кодом
`timeout` — это отсутствие эффекта, в отличие от истечения running lease.

Режимы `backend_atomic` и `observed_precondition` держат durable guard по source,
типу и неизменяемому external ID до подтвержденного результата или доказанного
отсутствия эффекта. Unknown, истечение lease и отмена workflow guard не
освобождают. Эти записи сериализуются внутри URM, но не между внешними
администраторами; observed-план раскрывает ограничение `external_writer_race`
до подтверждения.

Worker выполняет один порядок: claim, сверка замороженной идентичности и живое
чтение цели, один вызов действия с ключом `resource-operation:<id>`, проекция
результата, complete. Ошибка до вызова — безопасный отказ с кодом; ошибка после
вызова — `effect_unknown` и неповторяемая ошибка activity. Локальный timeout до
вызова адаптера не превращает `unknown` API в `failed`: пока API хранит
неопределенный исход, журнал показывает неопределенность.

Коды ошибок: `unsupported`, `invalid_request`, `invalid_cursor`, `not_found`,
`permission_denied`, `conflict`, `invalid_secret`, `unavailable`, `timeout`,
`invalid_provider_response`, `identity_mismatch`, `effect_unknown`. Наружу
выдается фиксированное безопасное сообщение; сырой текст backend и переданные
значения в ошибку не входят. `effect_unknown` не становится успехом, adopt или
автоматическим повтором. Граф продолжается только при подтвержденном
`succeeded` и безопасном результате API; повтор completion возвращает
сохраненный исход.

## Провайдеры и пример

| Провайдер | Identity | Границы |
| --- | --- | --- |
| AD | `objectGUID`, нормализованный адаптером | DN — locator; пароли только secret; членство через access owner |
| OpenLDAP | `entryUUID` | DN — locator; нет immutable ID — `unavailable`, без fallback на DN |
| Keycloak | object `id` внутри настроенного realm/source | username и path изменяемы; credential secret; роли и членство через access owner |

В AD управляемое создание идет через ADWS с Kerberos и проверкой серверной
идентичности. Без ADWS оно отклоняется до эффекта, отката на LDAP Add нет, а
операции без доказуемой серверной проверки не объявляются атомарными; явные
варианты `*_observed` появляются только при `allow_observed_writes`. В OpenLDAP
перемещение — одна транзакция RFC 5805 с проверкой контейнера по неизменяемому
ID и намеренным изменением служебных меток родителя. Запись членств OpenLDAP
требует явного opt-in и использует одну транзакцию RFC 5805 с assertions
UUID/CSN, overlay `memberOf` и контрольным чтением; пустой Modify с assertion
также намеренно меняет служебные метаданные.

Устанавливаемый пример того же интерфейса — пакет
`apps/worker/plugins/urm-inventory-netbox`
([EXAMPLE.md](../../apps/worker/plugins/urm-inventory-netbox/EXAMPLE.md)):
entry point `urm.plugins`, typed `config`, read-методы и `@action` с
`ResourceOperationResult`. Пакет не входит в продуктовый набор `apps/worker`.

Членство и сроки остаются у access owner и описаны в [доступах](access.md).
Создание в AD и границы протокола — в [ADWS](adws.md). Набор операций и
ограничения встроенных интеграций — в [провайдерах](providers.md).
