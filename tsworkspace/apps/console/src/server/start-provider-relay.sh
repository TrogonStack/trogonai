#!/bin/sh
set -eu

: "${OIDC_ISSUER:?Set OIDC_ISSUER for Console sign-in}"
: "${OIDC_CLIENT_ID:?Set OIDC_CLIENT_ID for Console sign-in}"
: "${TENANT_ACCOUNT:?Set TENANT_ACCOUNT for the relay workload}"
: "${PROVIDER_OAUTH_POLICY:?Set PROVIDER_OAUTH_POLICY to the absolute provider policy path}"
: "${TROGONAI_PROVIDER_RELAY_PORT:?Set TROGONAI_PROVIDER_RELAY_PORT to the relay loopback port}"
case "$TROGONAI_PROVIDER_RELAY_PORT" in
  0*|*[!0-9]*|??????*|8443) echo 'Use a separate relay port from 1 to 65535.' >&2; exit 1 ;;
esac
if [ "$TROGONAI_PROVIDER_RELAY_PORT" -gt 65535 ]; then
  echo 'Use a separate relay port from 1 to 65535.' >&2
  exit 1
fi
case "$PROVIDER_OAUTH_POLICY" in
  /*) ;;
  *) echo 'PROVIDER_OAUTH_POLICY must be an absolute path.' >&2; exit 1 ;;
esac
if ! command -v trogon-provider-gateway >/dev/null 2>&1; then
  echo 'Install trogon-provider-gateway on PATH in the relay terminal.' >&2
  exit 1
fi

exec trogon-provider-gateway serve-provider-console \
  --origin https://localhost:8443 --issuer "$OIDC_ISSUER" \
  --client-id "$OIDC_CLIENT_ID" --tenant "$TENANT_ACCOUNT" \
  --provider-oauth "$PROVIDER_OAUTH_POLICY" --port "$TROGONAI_PROVIDER_RELAY_PORT"
