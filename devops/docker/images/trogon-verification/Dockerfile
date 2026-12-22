# syntax=docker/dockerfile:1
FROM bufbuild/buf:1.70.0 AS buf
FROM rust:1.100.1-slim-trixie AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential cmake pkg-config \
    && rm -rf /var/lib/apt/lists/*

COPY --from=buf /usr/local/bin/buf /usr/local/bin/buf
ARG TARGETARCH
ARG CARGO_BUILD_JOBS
ENV CARGO_INCREMENTAL=0
WORKDIR /src

RUN --mount=type=bind,source=rsworkspace,target=/src,rw \
    --mount=type=bind,source=proto,target=/proto \
    --mount=type=bind,source=brand,target=/brand \
    --mount=type=bind,source=projects/verification-platform/merged.py,target=/projects/verification-platform/merged.py \
    --mount=type=cache,id=trogonai-buf,target=/root/.cache/buf,sharing=locked \
    --mount=type=cache,id=trogonai-rust-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=trogonai-rust-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=trogon-verification-rust-1.100.1-${TARGETARCH},target=/src/target,sharing=locked \
    find . -path ./target -prune -o -type f -exec touch {} + \
    && cargo build --locked --release --features trogon-verification/scheduler-target \
        --package trogon-verification --bin trogon-verification \
        --package t3code-scheduler --bin t3code-scheduler \
    && install -D /src/target/release/trogon-verification /out/trogon-verification \
    && install -D /src/target/release/t3code-scheduler /out/t3code-scheduler

FROM debian:trixie-20261104-slim AS base
LABEL org.opencontainers.image.source="https://github.com/TrogonStack/trogonai"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 trogon \
    && useradd --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin trogon

ENV TROGON_SCHEDULER_REQUIRE_VERIFIED_ROUTE=true
USER 65532:65532
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/trogon-verification"]

FROM base AS prebuilt
ARG TARGETARCH
COPY --from=binaries --chmod=0755 ${TARGETARCH}/trogon-verification /usr/local/bin/trogon-verification
COPY --from=binaries --chmod=0755 ${TARGETARCH}/t3code-scheduler /usr/local/bin/t3code-scheduler

FROM base AS runtime
COPY --from=builder /out/ /usr/local/bin/
