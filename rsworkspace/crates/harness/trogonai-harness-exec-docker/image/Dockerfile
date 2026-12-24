FROM rust:1.90-bookworm AS build
WORKDIR /build
COPY src/relay_protocol ./relay_protocol
COPY src/bin/trogonai-egress-relay ./bin/trogonai-egress-relay
RUN rustc --edition=2024 -D warnings ./bin/trogonai-egress-relay/main.rs -o /trogonai-egress-relay

FROM ubuntu:noble
RUN apt-get update && apt-get install --yes --no-install-recommends curl ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /trogonai-egress-relay /usr/local/bin/trogonai-egress-relay
WORKDIR /workspace
