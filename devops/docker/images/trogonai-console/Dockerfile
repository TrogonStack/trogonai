# syntax=docker/dockerfile:1
#
# The chart runs this image once for the HTTPS web server and once for the loopback relay.
#
#   docker build -f devops/docker/images/trogonai-console/Dockerfile --target runtime -t trogonai-console:dev .

# The built app is the same for every platform, so build it once on the builder's.
FROM --platform=$BUILDPLATFORM node:26.15.1-bookworm-slim@sha256:7aca44a7e957ff8170d0ea1fcfdc4c5828cd31927abd829007d4e5b668ad207e AS web

WORKDIR /build
RUN npm install --global --ignore-scripts pnpm@11.5.1
COPY tsworkspace/package.json tsworkspace/pnpm-lock.yaml tsworkspace/pnpm-workspace.yaml tsworkspace/.npmrc ./
COPY tsworkspace/apps/console/package.json apps/console/
COPY tsworkspace/packages/proto/package.json packages/proto/
COPY tsworkspace/packages/connect-nats/package.json packages/connect-nats/
RUN --mount=type=cache,id=trogonai-pnpm-store,target=/pnpm/store,sharing=locked \
    pnpm --store-dir=/pnpm/store --filter @trogonai/console... install --frozen-lockfile --ignore-scripts
COPY tsworkspace/apps/console apps/console
COPY tsworkspace/packages/proto packages/proto
COPY tsworkspace/packages/connect-nats packages/connect-nats
RUN pnpm --filter @trogonstack/connect-nats build
RUN pnpm --filter @trogonai/console build

# Only the Node runtime itself, for the target platform.
FROM node:26.15.1-bookworm-slim@sha256:7aca44a7e957ff8170d0ea1fcfdc4c5828cd31927abd829007d4e5b668ad207e AS node

FROM rust:1.100.1-slim-trixie AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential cmake pkg-config \
    && rm -rf /var/lib/apt/lists/*

ARG TARGETARCH
ARG CARGO_BUILD_JOBS
ENV CARGO_INCREMENTAL=0
WORKDIR /src

RUN --mount=type=bind,source=rsworkspace,target=/src,rw \
    --mount=type=bind,source=docs/public/connector-fixtures,target=/docs/public/connector-fixtures \
    --mount=type=cache,id=trogonai-rust-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=trogonai-rust-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=trogonai-console-rust-1.100.1-${TARGETARCH},target=/src/target,sharing=locked \
    find . -path ./target -prune -o -type f -exec touch {} + \
    && CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --locked --release --package trogon-provider-gateway --bin trogon-provider-gateway \
    && CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --locked --release --package trogon-console-nats-backend --bin trogon-console-nats-backend \
    && install -D /src/target/release/trogon-provider-gateway /out/trogon-provider-gateway \
    && install -D /src/target/release/trogon-console-nats-backend /out/trogon-console-nats-backend

# The runtime glibc must support binaries built on the native CI runners.
FROM debian:trixie-20261104-slim AS base

LABEL org.opencontainers.image.source="https://github.com/TrogonStack/trogonai"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libatomic1 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 trogon \
    && useradd --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin trogon

COPY --from=node /usr/local/bin/node /usr/local/bin/node
WORKDIR /app
COPY --from=web /build/apps/console/package.json /build/apps/console/dashboard.toml ./
COPY --from=web /build/apps/console/node_modules/smol-toml/ node_modules/smol-toml/
COPY --from=web /build/apps/console/dist dist
COPY --from=web /build/apps/console/src/lib/dashboard-path.ts /build/apps/console/src/lib/dashboard-features.ts /build/apps/console/src/lib/service-bridge.ts src/lib/
COPY --from=web /build/apps/console/src/server src/server
COPY --from=web /build/apps/console/server/dist server/dist

ENV NODE_ENV=production
USER 65532:65532
STOPSIGNAL SIGTERM

# Set TROGONAI_HEALTHCHECK_TARGET=relay in the container that runs the relay.
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
    CMD ["node", "src/server/healthcheck.ts"]

CMD ["node", "src/server/start-provider-console.ts"]

FROM base AS prebuilt

ARG TARGETARCH
COPY --from=binaries --chmod=0755 ${TARGETARCH}/trogon-provider-gateway /usr/local/bin/trogon-provider-gateway
COPY --from=binaries --chmod=0755 ${TARGETARCH}/trogon-console-nats-backend /usr/local/bin/trogon-console-nats-backend

FROM base AS runtime

COPY --from=builder /out/trogon-provider-gateway /usr/local/bin/trogon-provider-gateway
COPY --from=builder /out/trogon-console-nats-backend /usr/local/bin/trogon-console-nats-backend
