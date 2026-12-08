# syntax=docker/dockerfile:1
#
# Leases Docker Cloud Sandboxes over NATS. The
# `trogon-sandbox-docker-sandboxes-worker` chart runs this image as
# `trogon-sandbox-docker-sandboxes-worker`. The build context is the repository root:
#
#   docker build -f devops/docker/images/trogon-sandbox-docker-sandboxes-worker/Dockerfile -t trogon-sandbox-docker-sandboxes-worker:dev .
#
# Pass `--build-arg CARGO_BUILD_JOBS=<n>` to cap the compile jobs.
FROM rust:1.100.1-slim-trixie AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential cmake pkg-config \
    && rm -rf /var/lib/apt/lists/*

ARG TARGETARCH
# Caps parallel compile jobs on a shared host. Left unset, cargo uses every CPU.
ARG CARGO_BUILD_JOBS
ENV CARGO_INCREMENTAL=0
WORKDIR /src

RUN --mount=type=bind,source=rsworkspace,target=/src,rw \
    --mount=type=cache,id=trogonai-rust-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=trogonai-rust-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=trogonai-rust-1.100.1-${TARGETARCH},target=/src/target,sharing=locked \
    find . -path ./target -prune -o -type f -exec touch {} + \
    && CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --locked --release --package trogon-sandbox-docker-sandboxes-worker --bin trogon-sandbox-docker-sandboxes-worker \
    && install -D /src/target/release/trogon-sandbox-docker-sandboxes-worker /out/trogon-sandbox-docker-sandboxes-worker

# Trixie's glibc is newer than the one on the CI runners that compile the
# prebuilt binaries, so those binaries load here.
FROM debian:trixie-20261104-slim AS base

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 trogon \
    && useradd --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin trogon

RUN install -d -o 65532 -g 65532 -m 0700 /var/lib/trogon-sandbox-docker-sandboxes

USER 65532:65532

STOPSIGNAL SIGTERM

ENTRYPOINT ["/usr/local/bin/trogon-sandbox-docker-sandboxes-worker"]

# CI compiles each architecture natively and passes the binaries in as the
# `binaries` build context.
FROM base AS prebuilt

ARG TARGETARCH
COPY --from=binaries --chmod=0755 ${TARGETARCH}/trogon-sandbox-docker-sandboxes-worker /usr/local/bin/trogon-sandbox-docker-sandboxes-worker

FROM base AS runtime

COPY --from=builder /out/trogon-sandbox-docker-sandboxes-worker /usr/local/bin/trogon-sandbox-docker-sandboxes-worker
