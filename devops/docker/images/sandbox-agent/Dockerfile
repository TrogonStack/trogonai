# syntax=docker/dockerfile:1
#
# Default image for coding workloads: git, a compiler toolchain, a shell with
# the usual search and JSON tools, and Python and Node for scripts. Build it
# once, push it to a registry your workers can pull from, and pass it as the
# lease image. The docker worker's default image is `sandbox-agent:dev`:
#
#   docker build -f devops/docker/images/sandbox-agent/Dockerfile -t sandbox-agent:dev .
FROM node:26.15.1-bookworm-slim@sha256:7aca44a7e957ff8170d0ea1fcfdc4c5828cd31927abd829007d4e5b668ad207e

LABEL org.opencontainers.image.source="https://github.com/TrogonStack/trogonai" \
    org.opencontainers.image.licenses="Apache-2.0"


ENV DEBIAN_FRONTEND=noninteractive \
    LANG=C.UTF-8 \
    GIT_TERMINAL_PROMPT=0

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      bash \
      build-essential \
      ca-certificates \
      curl \
      git \
      jq \
      less \
      openssh-client \
      patch \
      procps \
      python3 \
      python3-pip \
      python3-venv \
      ripgrep \
      unzip \
      xz-utils \
 && rm -rf /var/lib/apt/lists/*

RUN npm install --global --ignore-scripts pnpm@11.5.1 \
 && node --input-type=module -e "const [major, minor, patch] = process.versions.node.split('.').map(Number); if (major < 26 || (major === 26 && (minor < 15 || (minor === 15 && patch < 1)))) process.exit(1)" \
 && pnpm --version

# Commits made inside a sandbox need an identity; override per lease with env.
RUN git config --system user.name "sandbox" \
 && git config --system user.email "sandbox@localhost" \
 && git config --system init.defaultBranch main \
 && git config --system --add safe.directory '*'

RUN groupadd --gid 65532 sandbox \
 && useradd --no-log-init --uid 65532 --gid 65532 --shell /bin/bash --create-home --home-dir /home/sandbox sandbox \
 && mkdir -p /workspace \
 && chown 65532:65532 /workspace

ENV HOME=/home/sandbox
USER 65532:65532
WORKDIR /workspace
CMD ["sleep", "infinity"]
