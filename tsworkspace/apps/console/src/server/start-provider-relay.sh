#!/bin/sh
set -eu

: "${OIDC_ISSUER:?Set OIDC_ISSUER for Console sign-in}"
if [ -n "${OIDC_CLIENT_ID:-}" ] && [ -n "${OIDC_PROXY_AUDIENCE:-}" ]; then
  echo 'Configure only one of OIDC_CLIENT_ID and OIDC_PROXY_AUDIENCE.' >&2
  exit 1
fi
case "${TROGONAI_PROVIDER_RELAY_AUTH_MODE:-${TROGONAI_CONSOLE_AUTH_MODE-oidc}}" in
  oidc|direct-oidc)
    set -- --auth-mode direct-oidc --client-id "${OIDC_CLIENT_ID:?Set OIDC_CLIENT_ID for Console sign-in}" ;;
  trusted-proxy)
    set -- --auth-mode trusted-proxy --proxy-audience "${OIDC_PROXY_AUDIENCE:?Set OIDC_PROXY_AUDIENCE for proxy sign-in}" ;;
  jwt-only)
    set -- --auth-mode jwt-only --proxy-audience "${OIDC_PROXY_AUDIENCE:?Set OIDC_PROXY_AUDIENCE for bearer-only access}" ;;
  *) echo 'Set TROGONAI_PROVIDER_RELAY_AUTH_MODE to direct-oidc, trusted-proxy or jwt-only.' >&2; exit 1 ;;
esac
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
  --origin "${VITE_PROVIDER_CONSOLE_ORIGIN:-https://localhost:8443}" --issuer "$OIDC_ISSUER" \
  "$@" --tenant "$TENANT_ACCOUNT" \
  --provider-oauth "$PROVIDER_OAUTH_POLICY" --port "$TROGONAI_PROVIDER_RELAY_PORT"
