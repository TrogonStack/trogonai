ARG NODE_VERSION=26
FROM node:${NODE_VERSION}-bookworm-slim AS node
RUN cp -L /usr/lib/*/libatomic.so.1 /libatomic.so.1

FROM python:3.11-slim
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /libatomic.so.1 /usr/local/lib/libatomic.so.1
RUN ldconfig
