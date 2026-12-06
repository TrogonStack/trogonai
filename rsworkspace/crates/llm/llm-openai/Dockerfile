# ── Build stage ───────────────────────────────────────────────────────────────
FROM rust:1.85-slim AS builder

RUN apt-get update && apt-get install -y pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*

WORKDIR /workspace

# Copy workspace manifests first for layer caching.
COPY Cargo.toml Cargo.lock ./
COPY crates/llm/llm-types/Cargo.toml          crates/llm/llm-types/Cargo.toml
COPY crates/llm/llm-openai/Cargo.toml         crates/llm/llm-openai/Cargo.toml
COPY crates/platform/trogon-nats/Cargo.toml   crates/platform/trogon-nats/Cargo.toml
COPY crates/platform/trogon-std/Cargo.toml    crates/platform/trogon-std/Cargo.toml

# Stub sources so cargo can resolve the dependency graph.
RUN mkdir -p \
    crates/llm/llm-types/src \
    crates/llm/llm-openai/src \
    crates/platform/trogon-nats/src \
    crates/platform/trogon-std/src && \
    echo "fn main(){}" > crates/llm/llm-openai/src/main.rs && \
    touch crates/llm/llm-types/src/lib.rs \
          crates/platform/trogon-nats/src/lib.rs \
          crates/platform/trogon-std/src/lib.rs

RUN cargo build --release -p llm-openai 2>/dev/null || true

# Copy real sources and build.
COPY crates/ crates/
RUN cargo build --release -p llm-openai

# ── Runtime stage ─────────────────────────────────────────────────────────────
FROM debian:bookworm-slim

RUN apt-get update && \
    apt-get install -y ca-certificates libssl3 wget && \
    rm -rf /var/lib/apt/lists/*

COPY --from=builder /workspace/target/release/llm-openai /usr/local/bin/llm-openai

ENV RUST_LOG=info

CMD ["llm-openai"]
