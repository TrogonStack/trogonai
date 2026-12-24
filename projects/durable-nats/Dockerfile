FROM docker.io/library/rust:1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS build
RUN apt-get update && apt-get install -y --no-install-recommends protobuf-compiler && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY rsworkspace/ rsworkspace/
WORKDIR /src/projects/durable-nats
COPY projects/durable-nats/Cargo.toml projects/durable-nats/Cargo.lock projects/durable-nats/build.rs ./
COPY projects/durable-nats/telemetry/ telemetry/
COPY projects/durable-nats/sdks/rust/ sdks/rust/
COPY projects/durable-nats/src/ src/
COPY projects/durable-nats/proto/ proto/
COPY projects/durable-nats/tests/ tests/
RUN cargo build --locked --release --bin durable-nats && install target/release/durable-nats /usr/local/bin/durable-nats

FROM docker.io/library/debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/durable-nats /usr/local/bin/durable-nats
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/durable-nats"]
