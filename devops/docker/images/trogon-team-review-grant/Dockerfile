# syntax=docker/dockerfile:1
#
# One-shot trusted policy operator for Session review_focus input grants.
# Ships only `team-review-grant` from `trogon-team-rpc`. Bind an operator NATS
# identity and tenant at invoke time; the image ships no credentials. Build
# from the repository root:
#
#   docker build -f devops/docker/images/trogon-team-review-grant/Dockerfile \
#     --target runtime -t trogon-team-review-grant:dev .
#
# Pass `--build-arg CARGO_BUILD_JOBS=<n>` to cap the compile jobs.
FROM rust:1.100.1-slim-trixie AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential cmake pkg-config \
    && rm -rf /var/lib/apt/lists/*

ARG TARGETARCH
ARG CARGO_BUILD_JOBS
ENV CARGO_INCREMENTAL=0
WORKDIR /src

RUN --mount=type=bind,source=rsworkspace,target=/src,rw \
    --mount=type=cache,id=trogonai-rust-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=trogonai-rust-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=trogon-team-rpc-rust-1.100.1-${TARGETARCH},target=/src/target,sharing=locked \
    find . -path ./target -prune -o -type f -exec touch {} + \
    && CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --locked --release \
        --package trogon-team-rpc --bin team-review-grant \
    && install -D /src/target/release/team-review-grant /out/team-review-grant

# Trixie's glibc is newer than the one on the CI runners that compile the
# prebuilt binaries, so those binaries load here.
FROM debian:trixie-20261104-slim AS base

LABEL org.opencontainers.image.source="https://github.com/TrogonStack/trogonai"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 trogon \
    && useradd --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin trogon

USER 65532:65532

STOPSIGNAL SIGTERM

ENTRYPOINT ["/usr/local/bin/team-review-grant"]

# CI compiles each architecture natively and passes the binaries in as the
# `binaries` build context.
FROM base AS prebuilt

ARG TARGETARCH
COPY --from=binaries --chmod=0755 ${TARGETARCH}/team-review-grant /usr/local/bin/team-review-grant

FROM base AS runtime

COPY --from=builder /out/team-review-grant /usr/local/bin/team-review-grant
