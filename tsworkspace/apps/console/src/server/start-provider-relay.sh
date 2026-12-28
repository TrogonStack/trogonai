#!/bin/sh
set -eu

: "${OIDC_ISSUER:?Set OIDC_ISSUER for Console sign-in}"
if [ -n "${OIDC_CLIENT_ID:-}" ] && [ -n "${OIDC_PROXY_AUDIENCE:-}" ]; then
  echo 'Configure only one of OIDC_CLIENT_ID and OIDC_PROXY_AUDIENCE.' >&2
  exit 1
fi
case "${TROGONAI_CONSOLE_AUTH_MODE-oidc}" in
  oidc|direct-oidc)
    set -- --auth-mode direct-oidc "--client-id=${OIDC_CLIENT_ID:?Set OIDC_CLIENT_ID for Console sign-in}" "$@"
    if [ "${OIDC_REQUIRED_CLAIM+x}" ]; then
      set -- "$@" "--require-claim=${OIDC_REQUIRED_CLAIM:?Set OIDC_REQUIRED_CLAIM to NAME=VALUE}"
    fi
    case "${OIDC_REQUIRE_VERIFIED_EMAIL-false}" in
      true) set -- "$@" --require-verified-email ;;
      false) ;;
      *) echo 'Set OIDC_REQUIRE_VERIFIED_EMAIL to true or false.' >&2; exit 1 ;;
    esac ;;
  trusted-proxy)
    if [ "${OIDC_REQUIRED_CLAIM+x}" ] || [ "${OIDC_REQUIRE_VERIFIED_EMAIL-false}" != false ]; then
      echo 'Configure sign-in requirements at the trusted proxy.' >&2
      exit 1
    fi
    set -- --auth-mode trusted-proxy "--proxy-audience=${OIDC_PROXY_AUDIENCE:?Set OIDC_PROXY_AUDIENCE for proxy sign-in}" "$@" ;;
  *) echo 'Set TROGONAI_CONSOLE_AUTH_MODE to oidc, direct-oidc or trusted-proxy.' >&2; exit 1 ;;
esac
: "${TENANT_ACCOUNT:?Set TENANT_ACCOUNT for the relay workload}"
set -- "$@" --tenant "$TENANT_ACCOUNT"
: "${TROGONAI_PROVIDER_RELAY_PORT:?Set TROGONAI_PROVIDER_RELAY_PORT to the relay loopback port}"
case "$TROGONAI_PROVIDER_RELAY_PORT" in
  0*|*[!0-9]*|??????*|8443) echo 'Use a separate relay port from 1 to 65535.' >&2; exit 1 ;;
esac
if [ "$TROGONAI_PROVIDER_RELAY_PORT" -gt 65535 ]; then
  echo 'Use a separate relay port from 1 to 65535.' >&2
  exit 1
fi
case "${PROVIDER_OAUTH_POLICY-}" in
  /*) set -- "$@" --provider-oauth "$PROVIDER_OAUTH_POLICY" ;;
  '') if [ "${TROGONAI_CONSOLE_AUTH_MODE-oidc}" = oidc ]; then
        echo 'Set PROVIDER_OAUTH_POLICY for local Provider Settings.' >&2
        exit 1
      fi ;;
  *) echo 'PROVIDER_OAUTH_POLICY must be an absolute path.' >&2; exit 1 ;;
esac
if ! command -v trogon-provider-gateway >/dev/null 2>&1; then
  echo 'Install trogon-provider-gateway on PATH in the relay terminal.' >&2
  exit 1
fi

exec trogon-provider-gateway serve-provider-console \
  --origin "${VITE_PROVIDER_CONSOLE_ORIGIN:-https://localhost:8443}" --issuer "$OIDC_ISSUER" \
  "$@" --port "$TROGONAI_PROVIDER_RELAY_PORT"
