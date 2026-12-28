# syntax=docker/dockerfile:1
#
# Build context is the repo root: docker build -f apps/api/Dockerfile .
# (the SPA build stage needs apps/web, which is outside apps/api).

FROM node:26.15.1-trixie-slim AS web-builder
WORKDIR /web
COPY apps/web/package.json apps/web/package-lock.json ./
RUN npm ci
COPY apps/web/ ./
COPY templates/access-adopt.json templates/access-revoke.json templates/access-remove-observed.json /templates/
COPY apps/api/crates/urm-api/src/settings/branding.svg /api/crates/urm-api/src/settings/branding.svg
COPY apps/api/openapi.json /api/openapi.json
ARG URM_GIT_REVISION=unknown
ARG APP_VERSION
ENV VITE_APP_VERSION=$APP_VERSION VITE_URM_RELEASE=$URM_GIT_REVISION
# Hidden source maps: symbolication input for the API runtime, never referenced
# from the served assets and never copied into URM_API_STATIC_DIR.
RUN npm run build \
    && mkdir -p /web/sourcemaps \
    && cd /web/dist \
    && find . -type f -name '*.map' -exec sh -c \
       'mkdir -p "/web/sourcemaps/$(dirname "$1")" && mv "$1" "/web/sourcemaps/$1"' _ {} \;


FROM docker.io/library/buildpack-deps:trixie@sha256:9ee2912b56201d736f585ef31f2ded84cd003b072c500d771d754d02c7f66dcc AS rust-builder

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH
RUN set -eux; \
    arch="$(dpkg --print-architecture)"; \
    case "$arch" in \
        'amd64') rustArch='x86_64-unknown-linux-gnu'; rustupSha256='dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13'; ;; \
        'arm64') rustArch='aarch64-unknown-linux-gnu'; rustupSha256='62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125'; ;; \
        *) echo >&2 "unsupported architecture: $arch"; exit 1; ;; \
    esac; \
    url="https://static.rust-lang.org/rustup/archive/1.29.4/${rustArch}/rustup-init"; \
    curl -fsSL "$url" -o /tmp/rustup-init; \
    echo "${rustupSha256}  /tmp/rustup-init" | sha256sum -c -; \
    chmod +x /tmp/rustup-init; \
    /tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain 1.101.0 --default-host "${rustArch}"; \
    rm -f /tmp/rustup-init; \
    rustup component add rustfmt clippy; \
    rustc --version; \
    cargo --version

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


FROM debian:trixie-slim AS runtime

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
