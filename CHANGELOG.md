# Changelog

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
