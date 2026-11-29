# syntax=docker/dockerfile:1
#
# Docker worker: fulfills sandbox leases through a Docker daemon it reaches
# over /var/run/docker.sock, and runs `git` to prepare lease workspaces. The
# `sandbox-docker-worker` chart runs this image as
# `trogon-sandbox-docker-worker`.
#
# The image runs as root because the daemon socket is root-owned on most
# hosts; the chart also runs it privileged. The worker refuses to start
# without SANDBOX_EGRESS_PROXY_IMAGE, the egress sidecar image built from
# devops/docker/images/trogon-sandbox-egress-proxy. The build context is the
# repository root:
#
#   docker build -f devops/docker/images/trogon-sandbox-docker-worker/Dockerfile -t trogon-sandbox-docker-worker:dev .
#
# Pass `--build-arg CARGO_BUILD_JOBS=<n>` to cap the compile jobs.
FROM rust:1.96.0-slim-trixie AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential cmake pkg-config \
    && rm -rf /var/lib/apt/lists/*

ARG TARGETARCH
# Caps parallel compile jobs on a shared host. Left unset, cargo uses every CPU.
ARG CARGO_BUILD_JOBS
ENV CARGO_INCREMENTAL=0 \
    CARGO_TARGET_DIR=/cargo-target
WORKDIR /src

RUN --mount=type=bind,source=rsworkspace,target=/src,rw \
    --mount=type=cache,id=trogonai-rust-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=trogonai-rust-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=trogonai-rust-1.96.0-${TARGETARCH},target=/cargo-target,sharing=locked \
    find . -type f -exec touch {} + \
    && CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --locked --release --package trogon-sandbox-docker-worker --bin trogon-sandbox-docker-worker \
    && install -D /cargo-target/release/trogon-sandbox-docker-worker /out/trogon-sandbox-docker-worker

# Trixie's glibc is newer than the one on the CI runners that compile the
# prebuilt binaries, so those binaries load here.
FROM debian:trixie-20261104-slim AS base

ARG OCI_REVISION
LABEL org.opencontainers.image.source="https://github.com/TrogonStack/trogonai" \
    org.opencontainers.image.revision="${OCI_REVISION}" \
    org.opencontainers.image.licenses="Apache-2.0"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates git iproute2 util-linux \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 trogon \
    && useradd --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin trogon

STOPSIGNAL SIGTERM

ENTRYPOINT ["/usr/local/bin/trogon-sandbox-docker-worker"]

# CI compiles each architecture natively and passes the binaries in as the
# `binaries` build context.
FROM base AS prebuilt

ARG TARGETARCH
COPY --from=binaries --chmod=0755 ${TARGETARCH}/trogon-sandbox-docker-worker /usr/local/bin/trogon-sandbox-docker-worker

FROM base AS runtime

COPY --from=builder /out/trogon-sandbox-docker-worker /usr/local/bin/trogon-sandbox-docker-worker
