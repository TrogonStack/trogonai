# syntax=docker/dockerfile:1
#
# wasmkernel worker: fulfills sandbox leases as wasmkernel guests, one
# `trogon-sandbox-wasmkernel-host` process for each. It needs no KVM, no
# extra capability and no user namespaces.
#
# The image holds no wasmkernel kernel set and downloads none, because the
# kernel is GPL-2.0-only and the operator supplies it. Mount its folder
# read-only at /kernels and set TROGON_SANDBOX_WASMKERNEL_KERNELS_SHA256.
# The build context is the repository root:
#
#   docker build -f devops/docker/images/trogon-sandbox-wasmkernel-worker/Dockerfile -t trogon-sandbox-wasmkernel-worker:dev .
#
# Pass `--build-arg CARGO_BUILD_JOBS=<n>` to cap the compile jobs.
FROM rust:1.100.1-slim-trixie AS builder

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
    --mount=type=cache,id=trogonai-rust-1.100.1-${TARGETARCH},target=/cargo-target,sharing=locked \
    find . -type f -exec touch {} + \
    && CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --locked --release --package trogon-sandbox-wasmkernel-worker --bin trogon-sandbox-wasmkernel-worker --package trogon-sandbox-wasmkernel-host --bin trogon-sandbox-wasmkernel-host \
    && install -D /cargo-target/release/trogon-sandbox-wasmkernel-worker /out/trogon-sandbox-wasmkernel-worker \
    && install -D /cargo-target/release/trogon-sandbox-wasmkernel-host /out/trogon-sandbox-wasmkernel-host

# Trixie's glibc is newer than the one on the CI runners that compile the
# prebuilt binaries, so those binaries load here.
FROM debian:trixie-20261104-slim AS base

LABEL org.opencontainers.image.source="https://github.com/TrogonStack/trogonai" \
    org.opencontainers.image.licenses="Apache-2.0"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 trogon \
    && useradd --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin trogon \
    && install -d -m 0700 -o 65532 -g 65532 /var/lib/trogon-sandbox-wasmkernel

ENV TROGON_SANDBOX_WASMKERNEL_HOST_BINARY=/usr/local/bin/trogon-sandbox-wasmkernel-host \
    TROGON_SANDBOX_WASMKERNEL_KERNELS=/kernels

USER 65532:65532

STOPSIGNAL SIGTERM

ENTRYPOINT ["/usr/local/bin/trogon-sandbox-wasmkernel-worker"]

# CI compiles each architecture natively and passes the binaries in as the
# `binaries` build context.
FROM base AS prebuilt

ARG TARGETARCH
COPY --from=binaries --chmod=0755 ${TARGETARCH}/trogon-sandbox-wasmkernel-worker /usr/local/bin/trogon-sandbox-wasmkernel-worker
COPY --from=binaries --chmod=0755 ${TARGETARCH}/trogon-sandbox-wasmkernel-host /usr/local/bin/trogon-sandbox-wasmkernel-host

FROM base AS runtime

COPY --from=builder /out/trogon-sandbox-wasmkernel-worker /usr/local/bin/trogon-sandbox-wasmkernel-worker
COPY --from=builder /out/trogon-sandbox-wasmkernel-host /usr/local/bin/trogon-sandbox-wasmkernel-host
