# syntax=docker/dockerfile:1

FROM rust:1.100.1-slim-bookworm AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential cmake pkg-config \
    && rm -rf /var/lib/apt/lists/*

ARG TARGETARCH
ENV CARGO_INCREMENTAL=0 \
    CARGO_TARGET_DIR=/cargo-target
WORKDIR /src

RUN --mount=type=bind,source=rsworkspace,target=/src,rw \
    --mount=type=cache,id=trogonai-rust-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=trogonai-rust-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=trogonai-rust-1.100.1-${TARGETARCH},target=/cargo-target,sharing=locked \
    find . -type f -exec touch {} + \
    && cargo build --locked --release --package trogon-provider-gateway --bin trogon-provider-gateway --bin trogonai-llm-gateway \
    && install -D /cargo-target/release/trogon-provider-gateway /out/trogon-provider-gateway \
    && install -D /cargo-target/release/trogonai-llm-gateway /out/trogonai-llm-gateway

FROM debian:bookworm-20260518-slim AS runtime

LABEL org.opencontainers.image.source="https://github.com/TrogonStack/trogonai" \
    org.opencontainers.image.licenses="Apache-2.0"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 trogon \
    && useradd --uid 10001 --gid 10001 --no-create-home --shell /usr/sbin/nologin trogon \
    && install -d -o 10001 -g 10001 /var/log/trogon-provider-gateway

COPY --from=builder /out/trogon-provider-gateway /usr/local/bin/trogon-provider-gateway
COPY --from=builder /out/trogonai-llm-gateway /usr/local/bin/trogonai-llm-gateway

ENV TROGON_PROVIDER_GATEWAY_HOST=0.0.0.0 \
    TROGON_PROVIDER_GATEWAY_PORT=8317 \
    TROGON_LOG_DIR=/var/log/trogon-provider-gateway
USER 10001:10001
EXPOSE 8317
STOPSIGNAL SIGTERM

HEALTHCHECK NONE

ENTRYPOINT ["/usr/local/bin/trogon-provider-gateway"]
