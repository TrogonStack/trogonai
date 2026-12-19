FROM python:3.12-slim AS pythonlibs
RUN pip install --disable-pip-version-check --no-cache-dir --only-binary=:all: --target=/libs rich==14.2.0 prompt_toolkit==3.0.52
FROM node:24-bookworm
WORKDIR /opt/pi
COPY pi/ ./
RUN npm ci --ignore-scripts --no-audit --no-fund --fetch-retries=1
COPY --from=pythonlibs /libs /opt/libs
COPY freehand/src /opt/fh
USER node
