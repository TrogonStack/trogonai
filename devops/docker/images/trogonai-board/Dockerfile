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
    --mount=type=cache,id=trogonai-buf,target=/root/.cache/buf,sharing=locked \
    --mount=type=cache,id=trogonai-rust-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=trogonai-rust-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=trogonai-board-rust-1.100.1-${TARGETARCH},target=/src/target,sharing=locked \
    find . -path ./target -prune -o -type f -exec touch {} + \
    && CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --locked --release --package board-server --bin board-server \
    && install -D /src/target/release/board-server /out/trogonai-board

# The runtime glibc must support binaries built on the native CI runners.
FROM debian:trixie-20261104-slim AS base

LABEL org.opencontainers.image.source="https://github.com/TrogonStack/trogonai"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 trogon \
    && useradd --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin trogon

ENV BOARD_LISTEN=0.0.0.0:8080
USER 65532:65532
EXPOSE 8080
STOPSIGNAL SIGTERM

ENTRYPOINT ["/usr/local/bin/trogonai-board"]

FROM base AS prebuilt

ARG TARGETARCH
COPY --from=binaries --chmod=0755 ${TARGETARCH}/board-server /usr/local/bin/trogonai-board

FROM base AS runtime

COPY --from=builder /out/trogonai-board /usr/local/bin/trogonai-board
