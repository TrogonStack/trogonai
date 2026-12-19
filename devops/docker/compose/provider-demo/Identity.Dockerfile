FROM ghcr.io/spiffe/spire-server:1.16.0@sha256:ff546f4c62dafc479a0cd79eae9a7b6df2975754d75efd31706098e0d7548837 AS server
FROM ghcr.io/spiffe/spire-agent:1.16.0@sha256:ab3a8ce70435374cc5d84c81eabf0278dc046ddbc0a736d59694ba9e5975b1b6 AS agent
FROM node:26.15.1-bookworm-slim
WORKDIR /app
RUN install -d -m 0755 -o 9999 -g 9999 /run/spire
COPY --from=server /opt/spire/bin/spire-server /usr/local/bin/
COPY --from=agent /opt/spire/bin/spire-agent /usr/local/bin/
COPY --chmod=0444 spire-server.conf spire-agent.conf identity-server.mjs identity.mjs ./
USER 9999:9999
CMD ["node", "identity-server.mjs"]
