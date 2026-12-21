# syntax=docker/dockerfile:1
#
# Headless Chromium for browsing, screenshots and end-to-end tests inside a
# sandbox. Chromium runs as the unprivileged `browser` user; the lease's
# network policy must allow the hosts it visits.
#
#   docker build -f devops/docker/images/sandbox-browser/Dockerfile -t sandbox-browser:dev .
FROM node:26.15.1-bookworm-slim@sha256:7aca44a7e957ff8170d0ea1fcfdc4c5828cd31927abd829007d4e5b668ad207e

LABEL org.opencontainers.image.source="https://github.com/TrogonStack/trogonai" \
    org.opencontainers.image.licenses="Apache-2.0"


ENV DEBIAN_FRONTEND=noninteractive \
    LANG=C.UTF-8 \
    HOME=/tmp

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates \
      chromium \
      curl \
      fonts-liberation \
      fonts-noto-color-emoji \
      jq \
      procps \
 && rm -rf /var/lib/apt/lists/*

RUN npm install --global --ignore-scripts pnpm@11.5.1 \
 && node --input-type=module -e "const [major, minor, patch] = process.versions.node.split('.').map(Number); if (major < 26 || (major === 26 && (minor < 15 || (minor === 15 && patch < 1)))) process.exit(1)" \
 && pnpm --version \
 && groupadd --gid 65532 browser \
 && useradd --no-log-init --uid 65532 --gid 65532 --shell /bin/bash --no-create-home --home-dir /tmp browser
USER 65532:65532
WORKDIR /tmp

ENV CHROME_BIN=/usr/bin/chromium
CMD ["sleep", "infinity"]
