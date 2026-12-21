# Стенд URM

Один `docker-compose.yml`, три профиля:

| профиль | сервисы | зачем |
| --- | --- | --- |
| (без профиля) | `postgres`, `temporal`, `api`, `worker` | продуктовый стенд — локально и у клиента |
| `ops` | `temporal-ui` | наблюдение за воркфлоу |
| `harness` | `samba-ad`, `openldap`, `keycloak`, `stalwart`, `mailpit`, `harness-tools` | proof-harness: живые внешние системы для тестов |

Для новой установки сначала создайте приватную конфигурацию:

```bash
make compose-env
```

Команда создаёт `deploy/compose/.env` с правами `0600`, новым ключом шифрования,
секретом сессии, токеном worker и паролем Postgres. Существующий файл или symlink
не заменяется. Сохраните файл в защищённой резервной копии: потеря ключа не даёт
расшифровать сохранённые секреты. Для другого пути задайте
`URM_COMPOSE_ENV_FILE=/absolute/private/.env` во всех командах Make.

Для существующей установки используйте её прежнюю приватную конфигурацию.
Генератор не является командой обновления или ротации ключей.

По умолчанию Compose отправляет телеметрию на `https://otel.piping.space`, а API —
отчеты об ошибках в публичный проект URM GlitchTip (`1`). При необходимости
переопределите `OTEL_EXPORTER_OTLP_ENDPOINT` и `URM_ERROR_REPORTING_DSN` в приватном
файле окружения. Допустимые маршруты описаны в
[руководстве по эксплуатации](../../docs/ru/operations.md).
`.env.example` перечисляет дополнительные настройки без значений.
Профиль `harness` содержит публичные синтетические учётные данные и предназначен
только для изолированного стенда. Клиентская установка задаёт свой OIDC,
bootstrap-группу и параметры безопасности cookie.

## Продуктовый стенд

```bash
docker compose --env-file deploy/compose/.env -f deploy/compose/docker-compose.yml --profile ops up -d --wait
```

`api` применяет миграции до начала прослушивания и отвечает `/readyz` только
при живом Postgres; `worker` ждёт `api` и `temporal` по health.

### Установка и обновление схемы

API применяет встроенные SQLx migrations до начала прослушивания. Новая БД
проходит `0001_init.sql` и последующие миграции по порядку; установленная БД
получает только непримененные миграции. Примененные файлы и их checksum не
переписываются. Изменение схемы не включает reset, compatibility mode или
параллельный путь чтения старого формата. API и worker устанавливаются одной
согласованной парой.

Перед применением изменения к существующей установке проверяют обновление
на изолированной копии исходной схемы и данных. Нужны восстановимый backup,
проверка его восстановления и контроль сохранности пользователей и
аутентификации, источников, зашифрованных секретов и ключей, настроек,
конфигурации, ownership, сроков, отзыва и подлинной provenance активных
назначений. Unknown/pending grants и нужную им цепочку request/run/step нельзя
выбрасывать как тестовую историю или дополнять вымышленным успехом. Изменение
схемы не переписывает снимки принятых запусков и историю Temporal.

Для несовместимого обновления заранее закрывают прием новых операций,
приостанавливают maintenance schedules и завершают работу, требующую старого
worker. Остановка worker не приостанавливает расписания Temporal. До применения
новой пары проверяют отсутствие незавершенных внешних записей и компенсаций.
Неизвестный внешний результат требует разбора, а не сброса состояния.

Ошибка миграции или неизвестная схема блокирует запуск; удаление записей
о миграциях и reset не являются способом продолжить обновление. До приемки
сохраняют backup и согласованный план возврата API/worker, данных и ключей.
Откат не должен повторить внешний эффект или потерять право отзыва; старый
образ рядом с измененной схемой не считается проверенным откатом. Общая БД
Temporal не является целью reset. `make harness-reset` пересоздает только
локальный proof-harness выбранного Compose-проекта, не удаленный URM.

Политика `notice_policy.stages` и результаты доставки принадлежат API.
`urm.prepare-grant-notices` готовит должные письма, dispatcher исполняет
скалярное SMTP-действие отдельно от отзыва членства. Неизвестный внешний
исход не считается успехом и не допускает слепой повторной отправки.
Контракт - [управление доступами](../../docs/ru/access.md).

## E2E (Playwright)

```bash
make e2e   # Playwright на подготовленном изолированном API/Keycloak
```

Смоук против настоящих контейнеров, а не JSDOM/моков: `/readyz` api с живым
Postgres и рендер SPA через `api` (контейнер отдаёт собранный
SPA сам). Спеки — `apps/web/e2e/`, конфиг — `apps/web/playwright.config.ts`
(два проекта вьюпортов, скриншот/видео/трасса при падении в
`apps/web/playwright-report/` и `apps/web/test-results/`). `make e2e`
не создаёт и не сбрасывает стенд.

Локальный `make e2e` проверяет SPA и вход на подготовленном API/Keycloak.
`make e2e-temporal` проверяет каталоги, SSO/почту и onboarding/offboarding
на отдельном compose-стенде; LDAP-сиды и CA доступны внутри контейнеров
соответствующих сервисов. Проверки запускаются локально по потребности;
MR не создают CI-пайплайны.

## Proof-harness

```bash
make compose-env     # один раз для новой установки
make harness-up      # собрать openldap, поднять все сервисы стенда, засеять realm Keycloak и почту
make harness-verify  # каталоги против сидов и между собой, вход через Keycloak, доставка почты
make harness-reset   # пересоздать с чистыми сидами
make harness-down    # остановить
```

Источник правды о фикстуре каталога — `harness/directory-seed.json`: realm,
базовая OU, OU по подразделениям, группы, люди с UPN-суффиксами двух доменов,
делегированная сервисная учётка, политика паролей. Из него сидируются все
каталоги стенда, чтобы контрактные тесты провайдера ходили в разные
реализации с одним ожиданием. Пароли в файле не хранятся, их задают
`HARNESS_DIRECTORY_USER_PASSWORD` (у всех людей один) и
`HARNESS_DIRECTORY_SERVICE_PASSWORD`.

### `samba-ad` — моковая Active Directory

Образ `smblds/smblds` (Samba AD-DC, урезанный до LDAP/CLDAP), пин по
digest. При старте образ провиженит домен `URM.TEST`, выполняет скрипты из
`harness/samba/entrypoint.d/` (сидирование через `samba-tool` офлайн по
`sam.ldb`, идемпотентно) и запускает `samba`.

| что | значение |
| --- | --- |
| LDAPS с хоста | `ldaps://localhost:6636` (`SAMBA_LDAPS_HOST_PORT`) |
| base DN | `DC=urm,DC=test`; всё продуктовое — под `OU=URM` |
| администратор домена | `CN=Administrator,CN=Users,DC=urm,DC=test`, `HARNESS_SAMBA_ADMIN_PASSWORD` |
| сервисная учётка | `CN=svc-urm,OU=Service,OU=URM,DC=urm,DC=test` — полные права только внутри `OU=URM` |
| сертификат | самоподписанный CA из provision: `docker compose … cp samba-ad:/var/lib/samba/private/tls/ca.pem .`; CN сервера — `samba-ad.urm.test`. CA без Authority Key Identifier: строгая проверка X.509 (Python ≥ 3.13, OpenSSL 3) его отвергает, клиент снимает `VERIFY_X509_STRICT` или доверяет листу |
| нешифрованный LDAP | простой bind отвергается (`ldap server require strong auth = yes`), пароли ходят только по LDAPS |
| политика паролей | Сложность, минимальная длина, история и `account_lockout_threshold` берутся из сидов. Без порога неудачных попыток входа нельзя воспроизвести блокировку и проверить ее снятие. |

`harness/samba/verify.sh` — исполняемая спецификация стенда: LDAPS и
сертификат, полный набор людей/групп/UPN и руководителей из сидов от лица
`svc-urm`, отказ в
записи вне `OU=URM`, отказ простого bind по `ldap://`, отказ слабого пароля.

### `openldap` — второй LDAP-диалект

Debian `slapd` 2.6 из `harness/openldap/Dockerfile` (FROM `debian` по digest;
сторонних образов нет — `osixia/openldap` заброшен, Bitnami перевёл образы в
legacy). При первом старте `entrypoint.sh` генерирует CA и сертификат
сервера, загружает `cn=config` из `harness/openldap/config.ldif` через
`slapadd`, поднимает `slapd` и идемпотентно сидирует каталог скриптом
`seed-directory.py` из того же `directory-seed.json`, что и Samba. Контейнер
работает от пользователя `openldap`, без root.

| что | значение |
| --- | --- |
| LDAPS с хоста | `ldaps://localhost:6637` (`OPENLDAP_LDAPS_HOST_PORT`) |
| base DN | `dc=urm,dc=test`; всё продуктовое — под `ou=URM` |
| rootdn | `cn=admin,dc=urm,dc=test`, `HARNESS_OPENLDAP_ADMIN_PASSWORD` |
| сервисная учётка | `uid=svc-urm,ou=Service,ou=URM,dc=urm,dc=test` — запись только внутри `ou=URM` (ACL) |
| люди | `uid=<login>,ou=<подразделение>,ou=People,ou=URM,…`, `inetOrgPerson`, `mail = login@urm.test`, `manager` (DN руководителя) там, где задан сидами, `memberOf` от overlay `memberof` |
| группы | `cn=<name>,ou=Groups,ou=URM,…`, `groupOfNames` с `member` |
| сертификат | `docker compose … cp openldap:/var/lib/harness-tls/ca.pem .`; CN и SAN сервера — `openldap.urm.test` (плюс `openldap`, `localhost`) |
| нешифрованный LDAP | `olcSecurity: simple_bind=128` — простой bind по `ldap://` отвечает `confidentialityRequired` |
| политика паролей | overlay `ppolicy`, `cn=default,ou=Policies,dc=urm,dc=test`: минимальная длина и история из сидов, а также `pwdLockout: TRUE`, `pwdMaxFailure: 100`, `pwdLockoutDuration: 0` — чтобы административная блокировка (`pwdAccountLockedTime`, действие `directory.disable_user`) действовала бессрочно, а счётчик неудачных bind'ов не выключал учётки тестов. Проверки **сложности** в OpenLDAP без внешнего модуля нет — поле `complexity` действует только на Samba |

Диалектные различия против Samba осознанны: нет UPN-суффиксов (у людей
`mail`), группы — `groupOfNames`, а не AD `group`, отказ простого bind — код
13, а не 8. Контрактные тесты провайдера обязаны проходить на обоих.

`harness/openldap/verify.sh` повторяет спецификацию Samba: LDAPS и цепочка
сертификата, полный набор людей/групп/членств/руководителей из сидов от лица
`svc-urm`,
запись внутри `ou=URM` и отказ вне её, отказ простого bind по `ldap://`,
отказ короткого пароля и пароля из истории, а также bind-proof выключения
(`pwdAccountLockedTime` → rc 49, снятие атрибута → rc 0). Процесс slapd
остаётся непривилегированным; установка тестовых инструментов и контрактный
pytest используют отдельный `exec --user root` только в изолированном стенде.

### Сравнение каталогов

Каждый `verify.sh` пишет `people.txt` (логины), `memberships.txt`
(`группа логин`) и `managers.txt` (`руководитель логин` — по реальному
атрибуту `manager`) в `HARNESS_REPORT_DIR`. `harness/compare-directories.sh`
требует буквального совпадения между каталогами: это последний шаг
`make harness-verify` (отчёты в `harness/.report/`).

### `keycloak` — OIDC-провайдер поверх Samba AD

Образ `quay.io/keycloak/keycloak` по тегу и digest, `start-dev`. Realm `urm`
описан в `harness/keycloak/realm-urm.json`; `harness-tools` импортирует его
скриптом `import-realm.py` через Admin REST при `make harness-up`
(идемпотентно: существующий realm не трогается). DN федерации и сервисной
учётки скрипт выводит из `directory-seed.json`, секреты берёт из окружения.

| что | значение |
| --- | --- |
| адрес с хоста | `http://localhost:8180` (`KEYCLOAK_HOST_PORT`), realm `urm` |
| администратор | `admin`, `HARNESS_KEYCLOAK_ADMIN_PASSWORD` (bootstrap, realm `master`) |
| клиент | `urm`, confidential, секрет `HARNESS_KEYCLOAK_URM_CLIENT_SECRET`; включён password grant для тестов; redirect `http://localhost:8080/*`, `http://api:8080/*` |
| федерация | LDAPS `samba-ad.urm.test:636` от `svc-urm`, `vendor: ad`, READ_ONLY; CA берётся с тома `samba-tls` (`KC_TRUSTSTORE_PATHS`) — поэтому `samba-ad` объявляет сетевой алиас `samba-ad.urm.test`, Java сверяет имя хоста с сертификатом |
| группы | `group-ldap-mapper` из `OU=Groups` → группы realm; claim `groups` (имена без пути) в access/id token и userinfo |

`harness/keycloak/verify.py` — исполняемая спецификация: OIDC discovery,
вход каждого человека из сидов по password grant с ровно его группами в
claim `groups`, отказ неверному паролю (`invalid_grant`) и клиенту без
секрета.

### `stalwart` + `mailpit` — почта

`stalwart` (`stalwartlabs/stalwart` по digest) — почтовый сервер стенда;
`mailpit` (`axllent/mailpit` по digest) принимает всю его внешнюю почту и
отдаёт её тестам через API. Stalwart стартует в нормальном режиме, минуя
мастер первого запуска: entrypoint в compose кладёт `config.json` с
указателем на RocksDB, а `STALWART_RECOVERY_ADMIN` даёт администратора.
`harness/mail/configure-stalwart.py` идемпотентно создаёт домен `mail_domain`
из сида (`urm.qa` — настоящий TLD, потому что `EmailStr` боевых действий
`mail.*` отвергает зарезервированный `.test`), ящик
`login@<mail_domain>` на каждого человека из сидов (пароль
`HARNESS_DIRECTORY_USER_PASSWORD`), relay-маршрут на Mailpit, правило «вся
нелокальная почта — на relay», stdout-трейсер (штатный пишет в
`/var/log/stalwart`, которого в образе нет) и в конце вызывает
`ReloadSettings` — без него маршруты и трейсеры Stalwart применяет только
после рестарта процесса. AD-realm остаётся `urm.test`: он задаёт DN и
сертификаты, но не почтовые адреса.

| что | значение |
| --- | --- |
| management API / веб-админка | `http://localhost:8182` (`STALWART_ADMIN_HOST_PORT`), `admin`, `HARNESS_STALWART_ADMIN_PASSWORD`; API — JMAP-подобный `POST /jmap` (`x:Domain/set`, `x:Account/set`, `x:MtaRoute/set`, `x:Action/set`) |
| submission | SMTPS `localhost:2465` (`STALWART_SMTPS_HOST_PORT`), самоподписанный сертификат на `mail.urm.test`; порта 587 в этом режиме нет |
| Mailpit | `https://localhost:8025` (`MAILPIT_HOST_PORT`, только loopback), API `/api/v1/messages`, `/api/v1/search` |

`mailpit-tls` создаёт CA и сертификат с SAN `mailpit`, `localhost`,
`127.0.0.1` в томах изолированного compose-проекта. Приватный ключ сервера
доступен только Mailpit; отдельный том `mailpit-ca` содержит публичный CA.
`trust-ca.sh` добавляет публичный CA к системным корням контейнера:
`SSL_CERT_FILE` у Python/uv указывает на объединённый bundle, а не заменяет
системное доверие одним CA стенда. `harness-tools` получает этот bundle от
инициализатора; контейнеры контрактных тестов собирают его из своих корней.
Playwright добавляет CA через
`NODE_EXTRA_CA_CERTS` до запуска Node. Проверки цепочки и имени не отключаются.
Для доступа с хоста скопируйте `/mailpit-ca/ca.pem` из `mailpit-tls` и
передайте его клиенту как доверенный CA. `harness-reset` пересоздаёт сертификаты
вместе с остальными томами стенда; ключи не сохраняются в репозитории.

`harness/mail/verify.py`: ящик из сидов входит на SMTPS и отправляет письмо на
внешний домен, письмо появляется в Mailpit с теми же адресами, неверный
пароль отвергается.

### `harness-tools`

Одноразовый `python:3.13-slim` с `harness/` и адресами всех сервисов в
окружении — им `make harness-up` и `make harness-verify` запускают
`import-realm.py`, `configure-stalwart.py` и оба `verify.py`. Своего образа у
стенда нет: скрипты используют только стандартную библиотеку.

### CI

MR и рабочие ветки не запускают CI. Проверки стенда остаются локальными:
`make harness-up`, `make harness-verify` и `make e2e-temporal`.
CI защищённой основной ветки собирает обязательные образы и выполняет выпуск
и GitOps-деплой.
