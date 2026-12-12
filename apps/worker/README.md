# URM worker

The Python worker executes workflow graphs and provider activities through
Temporal. It obtains configuration and secrets and reports results through the
internal API; it has no direct access to the application database.

- [Write and install a connector](../../docs/en/connectors.md) /
  [Разработка коннектора](../../docs/ru/connectors.md)
- [Workflow contract](../../docs/en/workflows.md) /
  [Контракт процессов](../../docs/ru/workflows.md)
- [Runtime configuration and diagnosis](../../docs/en/operations.md) /
  [Эксплуатация](../../docs/ru/operations.md)
- [Development and tests](../../docs/en/development.md) /
  [Разработка и проверки](../../docs/ru/development.md)

`src/urm_worker/config.py` owns `URM_WORKER_*` settings. `runner.py` starts
health, connects to Temporal, registers plugin manifests and reconciles
schedules. Initial Temporal connection failure stops startup. The internal
worker token is `URM_INTERNAL_WORKER_TOKEN`, without the `URM_WORKER_` prefix.

From the repository root:

```bash
uv sync --locked --project apps/worker
make worker-test
```

Contract tests marked `contract` need the isolated live services and are
excluded from ordinary pytest. The Temporal test-server binary is downloaded
on the first test run; `URM_WORKER_TEST_SERVER_DIR` selects its cache location.
Do not point product tests at operational databases or directories.
