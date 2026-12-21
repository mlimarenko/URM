[Документация](README.md) · [English](../en/installation.md)

# Установка и обновление

## Локальное знакомство

Нужны Git, Docker Engine с Compose v2 и Python 3. Из корня репозитория можно
запустить единый установщик:

```sh
sh install.sh --auth local
# или с внешним OIDC / PKCE:
sh install.sh --auth oidc --oidc-issuer https://idp.example.com/realms/main --oidc-client-id urm --public-url https://urm.example.com
# или полный стенд harness (Keycloak, Samba AD, OpenLDAP, Stalwart, Mailpit):
sh install.sh --auth harness
```

Либо поднять стек вручную через Docker Compose:

```bash
git clone https://github.com/mlimarenko/URM.git
cd URM
make compose-env
export URM_LOCAL_ADMIN_USERNAME=operator
printf 'Пароль локального администратора (16–256 байт): '; IFS= read -rs URM_LOCAL_ADMIN_PASSWORD; printf '\n'
export URM_LOCAL_ADMIN_PASSWORD
docker compose --env-file deploy/compose/.env -f deploy/compose/docker-compose.yml build api worker
make harness-up
docker compose --env-file deploy/compose/.env -f deploy/compose/docker-compose.yml --profile harness up -d --wait api worker
```

Откройте `http://localhost:8080` и выберите локальный вход с только что
настроенными учетными данными администратора. Ввод пароля не отображается.
Сохраняйте обе переменные окружения при пересоздании контейнера API:
их изменение или удаление меняет конфигурацию локального администратора.
Профиль `harness` содержит тестовые каталоги,
Keycloak, почту и синтетические учетные записи. Их состав задан в
[`directory-seed.json`](../../deploy/compose/harness/directory-seed.json) и
[`realm-urm.json`](../../deploy/compose/harness/keycloak/realm-urm.json).
Это изолированный демонстрационный стенд, не готовая конфигурация организации.
Samba AD в нем не заменяет проверку коннектора на Windows Server AD.

Issuer OIDC демонстрационного стенда по умолчанию использует внутреннее
Docker-имя `keycloak`. Локальный вход выше не требует этого имени в браузере
хоста. Чтобы проверить SSO в браузере, настройте issuer, доступный под одной
идентичностью и браузеру, и API: одного внутреннего имени сервиса недостаточно.

`make compose-env` создает `deploy/compose/.env` с правами `0600`. Генератор
отказывается заменять существующий файл или symlink. Сохраните конфигурацию
в защищенной резервной копии: она содержит ключ шифрования секретов.
Для другого пути используйте `URM_COMPOSE_ENV_FILE=/absolute/private/urm.env`
во всех командах Make и тот же путь в `docker compose --env-file`.

## Установка организации

Не подключайте демонстрационные каталоги к рабочим процессам. Без профиля
`harness` Compose запускает Postgres, Temporal, API и worker. Настройте
свой IdP и параметры в приватном файле окружения:

| Переменная | Назначение |
| --- | --- |
| `URM_OIDC_ISSUER` | Доступный API и браузеру issuer OIDC |
| `URM_OIDC_CLIENT_ID`, `URM_OIDC_CLIENT_SECRET` | Зарегистрированный клиент (секрет можно опустить для PKCE) |
| `URM_OIDC_REDIRECT_URI` | Внешний URL с `/api/auth/callback` |
| `URM_OIDC_SCOPES`, `URM_OIDC_GROUPS_CLAIM`, `URM_OIDC_DISPLAY_NAME_CLAIM` | Пользовательские scopes и вложенные JSON-пути claims |
| `URM_BOOTSTRAP_ADMIN_GROUP` | Проверенная группа первоначального администратора |
| `URM_TRUSTED_PROXY_CIDRS` | Доверенные IP/CIDR прокси для `X-Forwarded-For`/`X-Forwarded-Proto` |
| `URM_API_DB_MAX_CONNECTIONS` | Размер пула соединений Postgres (`1..=200`, по умолчанию `10`) |
| `URM_WORKER_WORKFLOW_CONCURRENCY`, `..._ACTIVITY_CONCURRENCY`, `..._SYNC_CONCURRENCY` | Конкурентность очередей Temporal/sync у worker |
| `URM_WORKER_TEMPORAL_TLS_CA`, `..._CERT`, `..._KEY` | Опциональные PEM-пути TLS/mTLS для Temporal gRPC |
| `URM_SESSION_COOKIE_SECURE` | `true`, если браузер работает через HTTPS |
| `URM_API_IMAGE`, `URM_WORKER_IMAGE` | Согласованная пара образов |
| `API_HOST_PORT` | Публикуемый порт API, по умолчанию `8080` |

Остальные ключи перечислены в
[`.env.example`](../../deploy/compose/.env.example). Не заменяйте сгенерированный
файл этим списком пустых значений. Compose передаёт пустые значения OIDC как
отсутствующие, поэтому режимы локального администратора
(`URM_LOCAL_ADMIN_USERNAME`/`URM_LOCAL_ADMIN_PASSWORD`), внешнего OIDC/PKCE и
`--profile harness` работают без правки `docker-compose.yml`.

```bash
docker compose --env-file deploy/compose/.env -f deploy/compose/docker-compose.yml --profile ops up -d --wait
curl --fail http://localhost:8080/readyz
curl --fail http://localhost:8080/version
```

Профиль `ops` добавляет Temporal UI. Ограничьте доступ к административным
портам, разместите API за HTTPS и не публикуйте внутренний HTTP API worker.
Проверьте опубликованные порты Compose: демонстрационные значения не являются
сетевой политикой для рабочей установки.

После входа создайте секреты и источники, проверьте подключение и запустите
синхронизацию. Запись во внешнюю систему требует отдельных capabilities,
настройки источника и полномочий оператора. См.
[провайдеры](providers.md), [доступы](access.md) и [безопасность](security.md).

## Обновление и восстановление

1. Сохраните согласованную резервную копию Postgres, данных Temporal и ключей
   установки. Проверьте восстановление на отдельном стенде.
2. Изучите изменения версии и проверьте миграции на копии данных. API применяет
   встроенные SQLx migrations перед началом прослушивания. Не редактируйте
   примененные миграции или их checksum.
3. Для несовместимого обновления остановите прием операций и разберите
   незавершенные внешние записи, компенсации и неизвестные результаты.
   Остановка worker не останавливает расписания Temporal.
4. Обновите API и worker согласованной парой. Сохраните прежний ключ
   `URM_MASTER_KEY_V1` и остальные действующие версии ключей.
5. Проверьте `/readyz`, `/version`, вход, расшифровку секретов, источники,
   ожидающие запуски и обязательства отзыва доступа.

Старый образ с новой схемой БД не является проверенным откатом. Восстановление
должно сохранять execution pins, ownership назначений и историю внешних
эффектов. Не сбрасывайте неизвестный результат и не повторяйте запись вслепую.

### PostgreSQL 19

Поставляемый Compose использует образ `postgres:19-trixie`. Мажорные версии
PostgreSQL несовместимы по каталогу данных, а начиная с PostgreSQL 18 кластер
хранится в версионном каталоге внутри `/var/lib/postgresql`. Поэтому том
`postgres-data`, созданный PostgreSQL 18, не является кластером PostgreSQL 19:
официальный образ обнаруживает прежний каталог и завершается с ошибкой, а не
создаёт молча пустую базу.

Существующую установку переносят явно до смены образа на PostgreSQL 19.
Сохраните базу URM, обе базы Temporal (`temporal` и `temporal_visibility`) и их
роли; проверьте перенос на копии и перенесите все три базы в том PostgreSQL 19.
Сохраняйте прежний том до проверки перенесённых данных и истории Temporal. Не
удаляйте и не заменяйте `postgres-data`, не запускайте `docker compose down -v`
или `make harness-reset` и не принимайте пустую базу за результат обновления:
эти действия разрушительны и не являются путём обновления.

`make harness-down` сохраняет тома. `make harness-reset` удаляет тома выбранного
локального Compose-проекта и пересоздает тестовые данные; это не команда
обновления или восстановления действующего URM.

Подробности профилей и тестового контура:
[`deploy/compose/README.md`](../../deploy/compose/README.md).
