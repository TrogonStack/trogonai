# syntax=docker/dockerfile:1

FROM bufbuild/buf:1.70.0 AS buf
FROM rust:1.100.1-slim-trixie AS build-tools

RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential cmake pkg-config python3 ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add wasm32-unknown-unknown
COPY --from=buf /usr/local/bin/buf /usr/local/bin/buf

ARG TARGETARCH
# Reuse the release pipeline's pinned Wasm tool and verify it before extraction.
RUN --mount=type=bind,source=.config/mise/mise.lock,target=/mise.lock python3 - <<'PY'
import hashlib, io, os, pathlib, tarfile, tomllib, urllib.request
with open("/mise.lock", "rb") as lock:
    tool, = tomllib.load(lock)["tools"]["github:bytecodealliance/wasm-tools"]
arch = {"arm64": "arm64", "amd64": "x64"}[os.environ["TARGETARCH"]]
release = tool["platforms.linux-" + arch]
with urllib.request.urlopen(release["url"], timeout=90) as response:
    data = response.read()
if "sha256:" + hashlib.sha256(data).hexdigest() != release["checksum"]:
    raise ValueError("wasm-tools checksum mismatch")
with tarfile.open(fileobj=io.BytesIO(data)) as archive:
    member, = [m for m in archive if m.isfile() and m.name.endswith("/wasm-tools")]
    exe = pathlib.Path("/usr/local/bin/wasm-tools")
    exe.write_bytes(archive.extractfile(member).read())
    exe.chmod(0o755)
PY

FROM build-tools AS builder
ARG CARGO_BUILD_JOBS=2
ENV CARGO_INCREMENTAL=0 GITHUB_WORKSPACE=/repo WASM_TOOLS_BIN=/usr/local/bin/wasm-tools
WORKDIR /repo
COPY devops/docker/images/trogon-workflow-server/image.json .
COPY devops/docker/images/trogon-workflow-server/ci/check-agent.py devops/docker/images/trogon-workflow-server/ci/
RUN --mount=type=bind,source=rsworkspace,target=/repo/rsworkspace,rw \
    --mount=type=bind,source=proto,target=/repo/proto \
    --mount=type=bind,source=.config/mise/tasks,target=/repo/.config/mise/tasks \
    --mount=type=cache,id=trogonai-buf,target=/root/.cache/buf,sharing=locked \
    --mount=type=cache,id=trogonai-rust-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=trogonai-rust-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=trogon-workflow-server-rust-1.100.1-${TARGETARCH},target=/repo/rsworkspace/target,sharing=locked \
    find rsworkspace -path rsworkspace/target -prune -o -type f -exec touch {} + \
    && SERVICE=trogon-workflow-server IMAGE_ARCH="$TARGETARCH" OUTPUT_DIR=/out \
       IMAGE_BINARIES="$(python3 -c 'import json; print(*json.load(open("image.json"))["binaries"])')" \
       .config/mise/tasks/github/workflows/container-artifacts/image-binary

FROM debian:trixie-20261104-slim AS base
LABEL org.opencontainers.image.source="https://github.com/TrogonStack/trogonai"
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 trogon \
    && useradd --uid 65532 --gid 65532 --no-create-home --shell /usr/sbin/nologin trogon
ENV HOME=/tmp/workflow-home PATH="/opt/trogon/bin:${PATH}"
USER 65532:65532
STOPSIGNAL SIGTERM
ENTRYPOINT ["/opt/trogon/bin/trogon-workflow-server"]
CMD ["--config", "/var/run/workflows/workflows.json"]

FROM base AS prebuilt
ARG TARGETARCH
COPY --from=binaries --chmod=0755 ${TARGETARCH}/trogon-workflow-server ${TARGETARCH}/trogon-workflows ${TARGETARCH}/trogonai-agent /opt/trogon/bin/

FROM base AS runtime
ARG TARGETARCH
COPY --from=builder --chmod=0755 /out/${TARGETARCH}/ /opt/trogon/bin/
