# syntax=docker/dockerfile:1

# Build context is apps/worker (docker build -f apps/worker/Dockerfile apps/worker).

FROM ghcr.io/astral-sh/uv:0.12.9-python3.13-trixie-slim AS builder

ENV UV_COMPILE_BYTECODE=1 \
    UV_LINK_MODE=copy \
    UV_PYTHON_DOWNLOADS=0 \
    UV_PROJECT_ENVIRONMENT=/app/.venv

WORKDIR /app

# ADWS Kerberos needs the pyspnego gssapi/krb5 build, which compiles against
# MIT krb5; runtime keeps only libgssapi-krb5-2. Слой стоит до COPY контекста:
# его содержимое не зависит от файлов репозитория, поэтому правка плагина или
# исходников не должна пересобирать пакеты.
RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential libkrb5-dev \
    && rm -rf /var/lib/apt/lists/*

# Манифесты — отдельным слоем: правки исходников не должны инвалидировать
# кэш установленных зависимостей. urm-example-plugin и urm-e2e-plugin —
# только dev-зависимости (тестовые фикстуры, --no-dev их не ставит), но
# uv sync --locked всё равно читает их pyproject.toml, чтобы проверить
# манифест против uv.lock, поэтому копируем и их. urm-directory-ldap,
# urm-mail-stalwart и urm-notify-smtp — настоящие (не dev) зависимости:
# --no-dev ставит их по-настоящему, поэтому им нужны не только pyproject.toml,
# но и полные исходники уже на этом шаге.
COPY pyproject.toml uv.lock .python-version ./
# Исходники e2e-фикстуры нужны, только когда URM_WORKER_INSTALL_DEV=1; в
# продуктовой сборке `--no-dev` их не ставит, но uv.lock всё равно читает её
# манифест (см. ниже).
COPY tests/fixtures/e2e_plugin/ tests/fixtures/e2e_plugin/
COPY tests/fixtures/example_plugin/ tests/fixtures/example_plugin/
# Пример частного провайдера — тоже dev-зависимость (entry point `urm.plugins`,
# ставится только при URM_WORKER_INSTALL_DEV=1); манифест нужен uv.lock и в
# продуктовой сборке.
COPY plugins/urm-inventory-netbox/ plugins/urm-inventory-netbox/
COPY plugins/urm-directory-ldap/ plugins/urm-directory-ldap/
COPY plugins/urm-mail-stalwart/ plugins/urm-mail-stalwart/
COPY plugins/urm-notify-smtp/ plugins/urm-notify-smtp/
COPY plugins/urm-access/ plugins/urm-access/
COPY plugins/urm-resource-operations/ plugins/urm-resource-operations/
COPY plugins/urm-access-github/ plugins/urm-access-github/
COPY plugins/urm-access-miro/ plugins/urm-access-miro/
COPY plugins/urm-access-google-workspace/ plugins/urm-access-google-workspace/
COPY plugins/urm-idp-keycloak/ plugins/urm-idp-keycloak/
COPY plugins/urm-access-yandex-cloud/ plugins/urm-access-yandex-cloud/
RUN uv sync --locked --no-dev --extra kerberos --no-install-project

# Теперь исходники и финальная установка самого пакета (non-editable — в
# рантайм-образ src/ не копируется, пакет должен быть самодостаточным).
# URM_WORKER_INSTALL_DEV=1 ставит dev-группу: её единственный потребитель —
# `make e2e-temporal`, которому нужно медленное действие `e2e.wait_for_flag`
# (dev-фикстура, в продуктовую сборку не входит). Продуктовая сборка оставляет
# значение по умолчанию 0 и dev-зависимостей не видит.
ARG URM_WORKER_INSTALL_DEV=0
COPY src/ src/
RUN if [ "$URM_WORKER_INSTALL_DEV" = "1" ]; then \
      uv sync --locked --extra kerberos --no-editable; \
    else \
      uv sync --locked --no-dev --extra kerberos --no-editable; \
    fi


FROM python@sha256:7c61056e61ac89e852de05f3dc6fa51a6dd2181797bceed46aa725dd7cb2cd3b AS runtime

# Ревизия сборки: image:worker:build передаёт URM_GIT_REVISION как build-arg.
# Её читает logging.py и пишет полем release в каждую строку лога; без аргумента
# поле — версия пакета.
ARG URM_GIT_REVISION

ENV PYTHONUNBUFFERED=1 \
    PYTHONDONTWRITEBYTECODE=1 \
    PATH="/app/.venv/bin:${PATH}" \
    URM_GIT_REVISION=${URM_GIT_REVISION}

# pip рантайму не нужен (.venv самодостаточен), а его вендорные msgpack и
# setuptools тянут HIGH в Trivy — удаляем вместе с ensurepip-колёсами.
# Минимальные исправленные версии PCRE2/OpenSSL проверяются явно:
# устаревшее apt-зеркало должно остановить сборку, а не выпустить уязвимый образ.
RUN apt-get update \
    && apt-get install -y --no-install-recommends libgssapi-krb5-2 \
    && apt-get upgrade -y \
    && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libpcre2-8-0)" ge '10.46-1~deb13u3' \
    && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libssl3t64)" ge '3.5.7-1~deb13u3' \
    && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' openssl-provider-legacy)" ge '3.5.7-1~deb13u3' \
    && rm -rf /var/lib/apt/lists/* \
    && python -m pip uninstall -y pip \
    && rm -rf /usr/local/lib/python3.13/ensurepip /usr/local/lib/python3.13/site-packages/pip* \
    && useradd --system --no-create-home --no-log-init --shell /usr/sbin/nologin --uid 10001 urm-worker

WORKDIR /app

COPY --from=builder /app/.venv /app/.venv

USER urm-worker

EXPOSE 8081

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD ["/app/.venv/bin/python", "-c", "import sys,urllib.request; sys.exit(0 if urllib.request.urlopen('http://127.0.0.1:8081/healthz', timeout=2).status == 200 else 1)"]

ENTRYPOINT ["/app/.venv/bin/python", "-m", "urm_worker"]
