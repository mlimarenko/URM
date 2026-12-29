# Changelog

## 0.0.6

- The dashboard and inactive accounts report now use the same sign-in filter. Missing login dates are not evidence of inactivity.
- Quick search opens the current match on Enter. Narrow table headers keep filters reachable. Successful runs no longer show an unconfirmed rollback for ordinary steps.

### На русском

- Обзор и отчёт одинаково считают неактивные учётные записи. Если источник не передал дату входа, это больше не считается признаком неактивности.
- Быстрый поиск открывает актуальный результат по Enter. На телефоне доступны фильтры узких столбцов. Успешные запуски не показывают ложное предупреждение об откате.

## 0.0.5

- The dashboard and inactive accounts report now use the same sign-in filter. Missing login dates are not evidence of inactivity.
- Quick search opens the current match on Enter. Narrow table headers keep filters reachable. Successful runs no longer show an unconfirmed rollback for ordinary steps.

### На русском

- Обзор и отчёт одинаково считают неактивные учётные записи. Если источник не передал дату входа, это больше не считается признаком неактивности.
- Быстрый поиск открывает актуальный результат по Enter. На телефоне доступны фильтры узких столбцов. Успешные запуски не показывают ложное предупреждение об откате.

## 0.0.4

### Upgrade notes

Compose and API tests now use PostgreSQL 19. Migrate existing PostgreSQL 18 data before switching images, including the URM, Temporal and visibility databases. Keep the old volume and encryption keys. See [Installation and upgrades](https://github.com/mlimarenko/URM/blob/main/docs/en/installation.md#upgrade-and-restore).

### Changes

- Grant multiple groups from a person's card with one confirmation and a shared expiry. Delegate exact accounts and groups without `sources.manage`.
- Review grant and revocation actors, directory results and linked runs in the person's history.
- Use managed Keycloak groups for onboarding and offboarding. The form checks the selected source and groups before creating the user. Direct Keycloak administration now requires `sources.manage` as well as `runs.start` and `access.manage`.
- Confirm Windows AD offboarding before URM revokes managed access and disables the selected account. OpenLDAP group membership remains read-only.
- The process editor places blocks automatically and includes a legend. Language and theme settings are in the user menu.
- Download matching version tags for `pipingspace/urm-api` and `pipingspace/urm-worker` from Docker Hub.

### На русском

- Compose и тесты API используют PostgreSQL 19. До смены образа перенесите базы URM, Temporal и видимости запусков с PostgreSQL 18. Сохраните прежний том и ключи шифрования.
- В карточке сотрудника можно выбрать несколько групп и подтвердить выдачу один раз. В истории видны инициаторы выдачи и отзыва, результат в каталоге и связанные запуски.
- Прием Keycloak проверяет группы до создания пользователя. Увольнение в Keycloak и Windows AD отзывает управляемые доступы сотрудника во всех источниках и отключает выбранную запись. Сторонние членства сохраняются.
- Конструктор сам размещает блоки. Появилась легенда, а выбор языка и темы перенесен в меню пользователя.

## 0.0.3

- **Event-driven & parallel workflow engine:** Replaced background polling with event-driven PostgreSQL notifications for live UI updates, signal-driven `RunTemplate` workflow waits, pooled HTTP transport, split workflow/sync task queues (`WorkerPools`), chunked directory sync, bulk SQL inventory upserts, dependency-backed `/readyz` checks, `prior_outputs` rollback context, and concurrent `parallel`/`join` execution.
- **Visual graph editor & portal UX:** Added `parallel`, `join`, and `approval` workflow blocks, drag-to-connect cards, drop-to-edge insertion, port wiring, focus dimming, zoom level-of-detail, desktop `Diagram | List` switcher, live graph validation, top-level `Steps` / `Graph` run tabs with node-to-step navigation, single-line status badges, and dark/light theme fixes.
- **Flexible authentication & deployment:** Added support for public PKCE OIDC clients without a client secret, configurable scopes and dotted claim paths (`groups`, display name), dynamic JWKS key-rotation refresh, trusted reverse-proxy CIDRs (`URM_TRUSTED_PROXY_CIDRS`) with conditional HSTS, configurable Postgres pool size (`URM_API_DB_MAX_CONNECTIONS`), interactive `install.sh` (`local`, `oidc`, `harness`), and version-tagged Docker images.
- **Documentation & UI tour:** Reworked `README.md` and added bilingual visual walkthroughs under `docs/en/UI-TOUR.md` and `docs/ru/UI-TOUR.md`.

### На русском

- **Событийный и параллельный движок процессов:** Переход на события PostgreSQL для мгновенного обновления интерфейса, сигнальные ожидания в `RunTemplate`, отдельные очереди для процессов и синхронизации (`WorkerPools`), пакетная синхронизация каталогов и bulk-SQL обновления, проверка БД в `/readyz`, передача `prior_outputs` в компенсации и параллельные ветки `parallel` / `join`.
- **Редактор графа и портал:** Блоки `parallel`, `join` и `approval`, соединение перетаскиванием на карточку, вставка на ребро и порты подключения, фокусная подсветка и детализация по масштабу, переключатель `Diagram | List` на десктопе, верхние вкладки `Steps` / `Graph` в запуске и исправление тёмной темы.
- **Гибкая аутентификация и установка:** Поддержка публичных PKCE-клиентов OIDC без секрета, настраиваемые scopes и вложенные JSON-пути claims, динамическое обновление JWKS, доверенные CIDR прокси (`URM_TRUSTED_PROXY_CIDRS`) и условный HSTS, настраиваемый пул Postgres (`URM_API_DB_MAX_CONNECTIONS`), единый установщик `install.sh` (`local`, `oidc`, `harness`) и тегированные Docker-образы.
- **Документация и обзор интерфейса:** Обновлён `README.md`, добавлены англоязычный и русскоязычный обзоры интерфейса (`docs/en/UI-TOUR.md`, `docs/ru/UI-TOUR.md`).

## 0.0.2

- Build the portal without the private Design System package registry.
- Improve keyboard access and actions in the process editor.
- Preserve source filters and improve table filter accessibility.

## 0.0.1

**Installation:** Start with an empty URM database and fresh workflow state.
Do not run this release against an earlier schema or change SQLx migration
checksums. Keep the existing data and encryption keys until you have verified
recovery. See [the upgrade guide](https://github.com/mlimarenko/URM/blob/v0.0.1/docs/en/releases.md#fresh-database-baseline).

- Start with 24 workflows for onboarding, directory operations and access
  management. Publishing the catalog does not run any workflow.
- Review requests, approve individual steps and follow the audit trail in the
  portal. Import the offboarding example separately to choose your own policy.
- Build the API, web portal and worker from source with Docker Compose.
  Telemetry export and error reporting are off unless you configure them.
- URM returns HTTP 409 if you try to delete a source that records where a
  person was created or a template referenced by an accepted run request.

[Install URM](https://github.com/mlimarenko/URM/blob/v0.0.1/docs/en/installation.md)

### Для существующих установок

**Для установки нужны пустая база URM и новое состояние процессов.**
Не запускайте URM на старой схеме базы и не меняйте контрольные суммы
миграций. Сохраните данные и ключи шифрования, проверьте восстановление и
прочтите [условия перехода](https://github.com/mlimarenko/URM/blob/v0.0.1/docs/ru/releases.md).

В комплекте 24 процесса. Синхронизация каталога публикует их, но не запускает.
Пример увольнения импортируется отдельно. Compose не отправляет телеметрию
и отчеты об ошибках без явной настройки.

[Установка URM](https://github.com/mlimarenko/URM/blob/v0.0.1/docs/ru/installation.md)
