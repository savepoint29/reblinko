
FROM node:24.19.0-alpine@sha256:d32cdf619f63fe0471182d08996dd516c6275bb5fd31ae06e55a570bd9e1ad43 AS web-builder
WORKDIR /web
COPY web/package.json web/package-lock.json web/tsconfig.json web/tsconfig.app.json web/tsconfig.facade.json web/.npmrc web/tailwind.config.cjs web/vite.config.ts web/index.html ./
RUN --mount=type=cache,target=/root/.npm \
    npm install --global npm@11.9.0 --no-audit --no-fund \
    && npm ci --no-audit --no-fund
COPY web/src ./src
COPY web/shared ./shared
COPY web/public ./public
COPY clients/typescript/src /clients/typescript/src
RUN npm run build

FROM rust:1.98.1-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e AS rust-builder
# Bind the source and web output; only the finished binary enters this layer.
# This also avoids duplicating a large toolchain layer on vfs builders.
RUN --mount=type=bind,source=.,target=/source,ro \
    --mount=type=bind,from=web-builder,source=/web/dist,target=/web-dist,ro \
    --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/build \
    mkdir -p /build/source/web/dist \
    && cp -a /source/. /build/source/ \
    && cp -a /web-dist/. /build/source/web/dist/ \
    && cd /build/source \
    && RUSTUP_TOOLCHAIN=1.98.1 CARGO_TARGET_DIR=/build/target cargo build --locked --release -p blinko-native --features embedded-web \
    && cp /build/target/release/blinko-native /tmp/blinko-native

FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251 AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl postgresql-client libpcre2-8-0 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 blinko \
    && useradd --uid 10001 --gid blinko --create-home --shell /usr/sbin/nologin blinko \
    && mkdir -p /data/blinko/files /data/blinko/operations \
    && chown -R blinko:blinko /data/blinko \
    && find / -xdev -type f -perm /6000 -exec chmod a-s {} +

COPY --from=rust-builder /tmp/blinko-native /usr/local/bin/blinko-native

USER blinko
WORKDIR /home/blinko
# BLINKO_BIND is deliberately not baked in: a platform that injects PORT for each
# instance must win, and the built-in default is already 0.0.0.0:3000, so omitting
# it changes nothing for Docker yet makes PORT effective elsewhere.
# Compose files mount named volumes explicitly: compose.yaml mounts separate
# files/operations volumes alongside PostgreSQL, while compose.sqlite.yaml mounts
# a single volume at /data/blinko so the database, WAL, attachments, and backups
# persist together without being shadowed by anonymous sub-volumes.
ENV BLINKO_STORAGE_ROOT=/data/blinko/files \
    BLINKO_OPERATIONS_ROOT=/data/blinko/operations
EXPOSE 3000
HEALTHCHECK --interval=10s --timeout=3s --start-period=20s --retries=6 \
    CMD curl -fsS "http://127.0.0.1:${PORT:-3000}/readyz" || exit 1

STOPSIGNAL SIGTERM
# One image serves every deployment: `all` stays the default, while platforms that
# forbid a resident worker (e.g. a serverless container) set BLINKO_MODE=server.
# `exec` keeps the process as PID 1 so SIGTERM still drives graceful shutdown.
CMD ["sh", "-c", "exec blinko-native ${BLINKO_MODE:-all}"]
