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
console_origin=${VITE_PROVIDER_CONSOLE_ORIGIN:-https://localhost:8443}
console_listener_port=${TROGONAI_CONSOLE_LISTEN_PORT:-}
if [ -z "$console_listener_port" ]; then
  case "$console_origin" in
    *://*:[0-9]*/*|*://*:[0-9]*) console_listener_port=${console_origin##*:}; console_listener_port=${console_listener_port%%/*} ;;
    *) console_listener_port=443 ;;
  esac
fi
case "$console_listener_port" in
  0*|*[!0-9]*|??????*) echo 'Use a valid Console listener port from 1 to 65535.' >&2; exit 1 ;;
esac
if [ "$console_listener_port" -gt 65535 ]; then
  echo 'Use a valid Console listener port from 1 to 65535.' >&2
  exit 1
fi
case "$TROGONAI_PROVIDER_RELAY_PORT" in
  0*|*[!0-9]*|??????*) echo 'Use a separate relay port from 1 to 65535.' >&2; exit 1 ;;
esac
if [ "$TROGONAI_PROVIDER_RELAY_PORT" -gt 65535 ]; then
  echo 'Use a separate relay port from 1 to 65535.' >&2
  exit 1
fi
if [ "$TROGONAI_PROVIDER_RELAY_PORT" -eq "$console_listener_port" ]; then
  echo 'TROGONAI_PROVIDER_RELAY_PORT must differ from the Console listener port.' >&2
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

nats_administration=0
if [ -n "${NATS_ADMINISTRATION_ACCESS:-}" ] || [ -n "${TROGONAI_NATS_ADMINISTRATION_PORT:-}" ]; then
  nats_administration=1
  : "${NATS_ADMINISTRATION_ACCESS:?Set NATS_ADMINISTRATION_ACCESS to the absolute NATS Administration access path}"
  : "${TROGONAI_NATS_ADMINISTRATION_PORT:?Set TROGONAI_NATS_ADMINISTRATION_PORT to the Console-owned backend port}"
  case "$TROGONAI_NATS_ADMINISTRATION_PORT" in
    0*|*[!0-9]*|??????*) echo 'Use a separate NATS Administration port from 1 to 65535.' >&2; exit 1 ;;
  esac
  if [ "$TROGONAI_NATS_ADMINISTRATION_PORT" -gt 65535 ] || [ "$TROGONAI_NATS_ADMINISTRATION_PORT" -eq "$TROGONAI_PROVIDER_RELAY_PORT" ] || [ "$TROGONAI_NATS_ADMINISTRATION_PORT" -eq "$console_listener_port" ]; then
    echo 'TROGONAI_NATS_ADMINISTRATION_PORT must differ from the Console and provider relay ports.' >&2
    exit 1
  fi
  case "$NATS_ADMINISTRATION_ACCESS" in
    /*) ;;
    *) echo 'NATS_ADMINISTRATION_ACCESS must be an absolute path.' >&2; exit 1 ;;
  esac
  if ! command -v trogon-console-nats-backend >/dev/null 2>&1; then
    echo 'Install trogon-console-nats-backend on PATH in the relay terminal.' >&2
    exit 1
  fi
fi

trogon-provider-gateway serve-provider-console \
  --origin "$console_origin" --issuer "$OIDC_ISSUER" \
  "$@" --port "$TROGONAI_PROVIDER_RELAY_PORT" &
provider_pid=$!
nats_pid=
if [ "$nats_administration" -eq 1 ]; then
  trogon-console-nats-backend serve-nats-administration \
    --origin "$console_origin" --tenant "$TENANT_ACCOUNT" \
    --relay-port "$TROGONAI_PROVIDER_RELAY_PORT" --port "$TROGONAI_NATS_ADMINISTRATION_PORT" \
    --access "$NATS_ADMINISTRATION_ACCESS" &
  nats_pid=$!
fi
cleanup() {
  kill "$provider_pid" ${nats_pid:+"$nats_pid"} 2>/dev/null || true
  wait "$provider_pid" ${nats_pid:+"$nats_pid"} 2>/dev/null || true
}
trap cleanup EXIT
trap 'cleanup; exit 143' TERM INT
if [ "$nats_administration" -eq 0 ]; then
  wait "$provider_pid"
  exit $?
fi
while kill -0 "$provider_pid" 2>/dev/null; do
  if ! kill -0 "$nats_pid" 2>/dev/null; then
    wait "$nats_pid" 2>/dev/null || true
    nats_pid=
    break
  fi
  sleep 0.05
done
status=0
wait "$provider_pid" || status=$?
exit "$status"
