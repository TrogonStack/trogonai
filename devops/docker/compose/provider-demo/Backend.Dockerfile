FROM rust:1.100.1-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends cmake && rm -rf /var/lib/apt/lists/*
WORKDIR /src/rsworkspace
ENV CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_BUILD_JOBS=4
ARG TARGETARCH
RUN --mount=type=bind,target=/src,rw \
    --mount=type=cache,id=trogonai-rust-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=trogonai-rust-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=provider-demo-rust-${TARGETARCH},target=/src/rsworkspace/target,sharing=locked \
    cargo build --locked -p trogon-provider-gateway --example local-console \
    && install -D target/debug/examples/local-console /out/local-console

FROM build AS check-build
RUN --mount=type=bind,target=/src,rw \
    --mount=type=cache,id=trogonai-rust-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=trogonai-rust-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=provider-demo-rust-${TARGETARCH},target=/src/rsworkspace/target,sharing=locked \
    cargo test --locked -p trogon-provider-gateway --example local-console --no-run --message-format=json-render-diagnostics >/tmp/build.json \
    && python3 -c 'import json,shutil; items=(json.loads(line) for line in open("/tmp/build.json")); shutil.copy2(next(x["executable"] for x in items if x.get("executable") and x["target"]["name"]=="local-console"),"/out/check")'

FROM trogonai-provider-demo-web:local AS runtime
USER root
# The OTLP HTTP client loads the platform trust store at startup even for
# the private HTTP collector. The slim Node image has no system CA bundle.
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
RUN install -d -m 0700 -o node -g node /var/lib/provider-demo /var/lib/provider-seal /var/lib/provider-bus
RUN install -d -m 0750 -o node -g node /run/trogonai-services
COPY --chmod=0444 devops/docker/compose/provider-demo/bootstrap.mjs devops/docker/compose/provider-demo/console-owner.mjs devops/docker/compose/provider-demo/realm.mjs /app/
USER node
FROM runtime AS check
COPY --from=check-build /out/check /usr/local/bin/check
ENTRYPOINT ["check", "--exact", "tests::compose_server", "--ignored", "--nocapture"]

FROM runtime AS backend
COPY --from=build /out/local-console /usr/local/bin/local-console
ENTRYPOINT ["local-console"]
