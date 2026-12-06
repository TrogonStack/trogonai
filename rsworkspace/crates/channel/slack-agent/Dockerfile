# ── Build stage ───────────────────────────────────────────────────────────────
FROM rust:1.85-slim AS builder

RUN apt-get update && apt-get install -y pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*

WORKDIR /workspace

# Copy workspace manifests first for layer caching.
COPY Cargo.toml Cargo.lock ./
COPY crates/channel/slack-types/Cargo.toml   crates/channel/slack-types/Cargo.toml
COPY crates/channel/slack-nats/Cargo.toml    crates/channel/slack-nats/Cargo.toml
COPY crates/channel/slack-agent/Cargo.toml   crates/channel/slack-agent/Cargo.toml
COPY crates/platform/trogon-nats/Cargo.toml  crates/platform/trogon-nats/Cargo.toml
COPY crates/platform/trogon-std/Cargo.toml   crates/platform/trogon-std/Cargo.toml

# Stub sources so cargo can resolve the dependency graph.
RUN mkdir -p \
    crates/channel/slack-types/src \
    crates/channel/slack-nats/src \
    crates/channel/slack-agent/src \
    crates/platform/trogon-nats/src \
    crates/platform/trogon-std/src && \
    echo "fn main(){}" > crates/channel/slack-agent/src/main.rs && \
    touch crates/channel/slack-types/src/lib.rs \
          crates/channel/slack-nats/src/lib.rs \
          crates/platform/trogon-nats/src/lib.rs \
          crates/platform/trogon-std/src/lib.rs

RUN cargo build --release -p slack-agent 2>/dev/null || true

# Copy real sources and build.
COPY crates/ crates/
RUN cargo build --release -p slack-agent

# ── Runtime stage ─────────────────────────────────────────────────────────────
FROM debian:bookworm-slim

RUN apt-get update && \
    apt-get install -y ca-certificates libssl3 wget && \
    rm -rf /var/lib/apt/lists/*

COPY --from=builder /workspace/target/release/slack-agent /usr/local/bin/slack-agent

ENV RUST_LOG=info

CMD ["slack-agent"]
