SHELL := /bin/bash
.SHELLFLAGS := -eu -o pipefail -c
.DEFAULT_GOAL := help

API_DIR := apps/api
WEB_DIR := apps/web
WORKER_DIR := apps/worker
URM_COMPOSE_ENV_FILE ?= deploy/compose/.env
export URM_COMPOSE_ENV_FILE
COMPOSE := docker compose --env-file "$(URM_COMPOSE_ENV_FILE)" -f deploy/compose/docker-compose.yml
CI_ADAPTERS := $(wildcard scripts/ci/*.py) deploy/compose/generate-env.py

.PHONY: help verify api-verify web-verify worker-verify worker-test e2e e2e-seed e2e-temporal fmt api-fmt web-fmt worker-fmt openapi-generate openapi-verify \
	compose-env harness-up harness-down harness-reset harness-verify ci-verify

help: ## Показать доступные цели
	@grep -hE '^[a-z][a-z-]*:.*?## ' $(MAKEFILE_LIST) \
		| awk 'BEGIN {FS = ":.*?## "} {printf "  \033[36m%-16s\033[0m %s\n", $$1, $$2}'

compose-env: ## Создать приватные ключи только для новой установки; существующий файл не заменяется
	python3 deploy/compose/generate-env.py "$(URM_COMPOSE_ENV_FILE)"

verify: api-verify web-verify worker-verify openapi-verify ci-verify ## Локальные проверки качества

ci-verify: ## Проверить Python-скрипты CI и подготовку окружения Compose
	uv run --locked --project $(WORKER_DIR) ruff format --check --config $(WORKER_DIR)/pyproject.toml $(CI_ADAPTERS)
	uv run --locked --project $(WORKER_DIR) ruff check --config $(WORKER_DIR)/pyproject.toml $(CI_ADAPTERS)
	uv run --locked --project $(WORKER_DIR) mypy --strict $(CI_ADAPTERS)

openapi-generate: ## Пересобрать публичный OpenAPI JSON и TypeScript SDK
	bash scripts/quality/openapi.sh generate

openapi-verify: ## Проверить, что OpenAPI JSON и SDK воспроизводятся из Rust-контракта
	bash scripts/quality/openapi.sh verify

api-verify: ## Rust: формат, компиляция, clippy, тесты, rustdoc, hygiene (deny/machete/audit/policy)
	cd $(API_DIR) && cargo fmt --all -- --check
	cd $(API_DIR) && cargo check --locked --workspace --all-targets --all-features
	cd $(API_DIR) && RUSTFLAGS="-Dunreachable-pub" cargo clippy --locked --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
# API tests share the migrated test database and seeded roles; parallel runners
# conflict on the local_admin singleton and role fixtures.
	cd $(API_DIR) && DATABASE_URL="$${URM_API_DATABASE_URL:?URM_API_DATABASE_URL is required}" REPORT_DIR="$(CURDIR)/.ci/secret-leak-gate" bash $(CURDIR)/scripts/ci/capture-api-tests.sh cargo test --locked --workspace --all-features -- --test-threads=1
	REPORT_DIR="$(CURDIR)/.ci/secret-leak-gate" LEAK_CANARY_PREFIX=urm-leak-canary- bash scripts/ci/secret-leak-gate.sh
	cd $(API_DIR) && RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --all-features --no-deps
	cd $(API_DIR) && bash $(CURDIR)/scripts/quality/rust-policy.sh
	cd $(API_DIR) && cargo-deny check
	cd $(API_DIR) && cargo-machete
	cd $(API_DIR) && cargo audit --no-yanked

web-verify: ## Frontend: prettier, eslint, типы, тесты, сборка, knip, jscpd, audit, policy
	cd $(WEB_DIR) && npm run format:check
	cd $(WEB_DIR) && npm run lint
	cd $(WEB_DIR) && npm run typecheck
	cd $(WEB_DIR) && npm run test
	cd $(WEB_DIR) && npm run build
	cd $(WEB_DIR) && npm run knip
	cd $(WEB_DIR) && npm run duplication
	cd $(WEB_DIR) && npm audit
	cd $(WEB_DIR) && bash $(CURDIR)/scripts/quality/frontend-policy.sh

worker-verify: ## Python: ruff, mypy strict, pytest, vulture, deptry, policy
	cd $(WORKER_DIR) && uv run ruff format --check .
	cd $(WORKER_DIR) && uv run ruff check .
	cd $(WORKER_DIR) && uv run mypy .
	cd $(WORKER_DIR) && uv run pytest -q
	cd $(WORKER_DIR) && uv run vulture src vulture_whitelist.py
	cd $(WORKER_DIR) && uv run deptry .
	cd $(WORKER_DIR) && bash $(CURDIR)/scripts/quality/type-ignore-policy.sh

worker-test: ## Python: только pytest (Temporal test server с time-skipping; после первого прогона — без сети)
	cd $(WORKER_DIR) && uv run pytest -q

e2e: ## Playwright против подготовленного изолированного стенда API + Keycloak + сиды
	: "$${E2E_BASE_URL:?E2E_BASE_URL required}" "$${HARNESS_KEYCLOAK_URL:?HARNESS_KEYCLOAK_URL required}" "$${URM_API_DATABASE_URL:?URM_API_DATABASE_URL required}"
	cd $(WEB_DIR) && npx playwright test $(E2E_SPECS)

e2e-seed: ## Засеять e2e-стенд: люди, источники, процессы, запуски, отмена
	sh scripts/ci/e2e-seed.sh

e2e-temporal: ## Сквозной прогон шаблона с Temporal: эффект в каталоге, убийство воркера посреди шага, отсутствие секретов в истории
	sh scripts/ci/e2e-temporal.sh

HARNESS_DIRECTORIES := samba-ad openldap
HARNESS_SERVICES := $(HARNESS_DIRECTORIES) keycloak stalwart mailpit
HARNESS_REPORT := deploy/compose/harness/.report
HARNESS_TOOLS := $(COMPOSE) --profile harness run --rm --no-deps harness-tools python3

harness-up: ## Поднять proof-harness (каталоги, Keycloak, Stalwart, Mailpit), дождаться health и засеять realm/почту
	$(COMPOSE) --profile harness up -d --build --wait $(HARNESS_SERVICES)
	$(HARNESS_TOOLS) /harness/keycloak/import-realm.py
	$(HARNESS_TOOLS) /harness/mail/configure-stalwart.py

harness-down: ## Остановить proof-harness, оставив тома
	$(COMPOSE) --profile harness down

harness-reset: ## Пересоздать proof-harness с чистыми сидами
	$(COMPOSE) --profile harness down --volumes
	$(MAKE) harness-up

harness-verify: ## Проверить каждый каталог против сидов (те же скрипты, что в CI) и сравнить каталоги между собой
	$(COMPOSE) --profile harness exec -T samba-ad sh /harness/samba/verify.sh
	$(COMPOSE) --profile harness exec -T openldap sh /harness/openldap/verify.sh
	rm -rf $(HARNESS_REPORT)
	for s in $(HARNESS_DIRECTORIES); do mkdir -p $(HARNESS_REPORT)/$$s; \
	  for f in people memberships managers; do $(COMPOSE) --profile harness exec -T $$s cat /tmp/harness-report/$$f.txt > $(HARNESS_REPORT)/$$s/$$f.txt; done; done
	sh deploy/compose/harness/compare-directories.sh $(HARNESS_REPORT)/samba-ad $(HARNESS_REPORT)/openldap
	$(HARNESS_TOOLS) /harness/keycloak/verify.py
	$(HARNESS_TOOLS) /harness/mail/verify.py

fmt: api-fmt web-fmt worker-fmt ## Привести форматирование в порядок

api-fmt:
	cd $(API_DIR) && cargo fmt --all

web-fmt:
	cd $(WEB_DIR) && npx prettier --write .

worker-fmt:
	cd $(WORKER_DIR) && uv run ruff format .
