# syntax=docker/dockerfile:1
#
# Build context is the repo root: docker build -f apps/api/Dockerfile .
# (the SPA build stage needs apps/web, which is outside apps/api).

FROM node:26.5.0-trixie-slim AS web-builder
WORKDIR /web
COPY apps/web/.npmrc apps/web/package.json apps/web/package-lock.json ./
RUN npm ci
COPY apps/web/ ./
COPY apps/api/crates/urm-api/src/settings/branding.svg /api/crates/urm-api/src/settings/branding.svg
ARG URM_GIT_REVISION=unknown
ENV VITE_URM_RELEASE=$URM_GIT_REVISION
# Hidden source maps: symbolication input for the API runtime, never referenced
# from the served assets and never copied into URM_API_STATIC_DIR.
RUN npm run build \
    && mkdir -p /web/sourcemaps \
    && cd /web/dist \
    && find . -type f -name '*.map' -exec sh -c \
       'mkdir -p "/web/sourcemaps/$(dirname "$1")" && mv "$1" "/web/sourcemaps/$1"' _ {} \;


FROM rust:1.100.0-slim-trixie AS rust-builder
WORKDIR /app
# Runtime revision identity: baked into the binary here so `GET /version` can
# report which commit the running image came from. Both args are optional: a
# plain `docker build` (and the compose stack) leaves them unset, and
# `option_env!` in `urm-api` then reports `null` instead of a fake value. An
# unset ARG is absent from the build environment; do not turn it into `ENV`,
# which would set an empty string and make `option_env!` return `Some("")`.
ARG URM_GIT_REVISION
ARG URM_BUILT_AT
COPY apps/api/ ./
RUN cargo build --locked --release --package urm-api


FROM debian@sha256:a99cfc517144bc59b1978475ec53b46ecabec7e43635402ee5b77cc54cd1b20a AS runtime

# The base predates the security updates. Fail closed on a stale apt mirror
# rather than publish PCRE2/OpenSSL below their patched revisions.
RUN apt-get update \
    && apt-get upgrade -y \
    && apt-get install -y --no-install-recommends ca-certificates wget \
    && dpkg --compare-versions \
       "$(dpkg-query -W -f='${Version}' libpcre2-8-0)" ge '10.46-1~deb13u3' \
    && dpkg --compare-versions \
       "$(dpkg-query -W -f='${Version}' libssl3t64)" ge '3.5.7-1~deb13u3' \
    && dpkg --compare-versions \
       "$(dpkg-query -W -f='${Version}' openssl-provider-legacy)" ge '3.5.7-1~deb13u3' \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --no-create-home --no-log-init --shell /usr/sbin/nologin --uid 10001 urm-api

COPY --from=rust-builder /app/target/release/urm-api /usr/local/bin/urm-api
COPY --from=web-builder /web/dist /app/web
# Symbolication input is intentionally outside URM_API_STATIC_DIR.
COPY --from=web-builder /web/sourcemaps /app/sourcemaps
COPY docs/third-party-notices/ /usr/share/doc/urm/third-party-notices/

# The API container serves the built SPA itself.
ENV URM_API_STATIC_DIR=/app/web

# The repository `templates/` directory is the one canonical catalog source:
# baked from the same repo-root build context, never copied into the image by
# hand. `POST /internal/catalog/sync` reads it from here.
COPY templates/ /app/catalog
ENV URM_API_CATALOG_DIR=/app/catalog

USER urm-api
WORKDIR /app
EXPOSE 8080
# /internal/* — never published in the compose stack's
# ports:, so this is documentation only, same as 8080 above.
EXPOSE 8090

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD ["wget", "--spider", "-q", "http://127.0.0.1:8080/healthz"]

ENTRYPOINT ["/usr/local/bin/urm-api"]
