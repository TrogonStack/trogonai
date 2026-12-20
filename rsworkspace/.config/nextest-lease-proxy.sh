#!/usr/bin/env bash
# nextest setup script: builds the lease proxy before the subprocess worker's tests start, and names it in
# SANDBOX_EGRESS_PROXYD. Nextest runs every test in its own process, so tests that built it themselves spent
# minutes queueing on Cargo's lock and then started the proxy on a machine still busy compiling (#3720).
set -euo pipefail

if [[ -n "${SANDBOX_EGRESS_PROXYD:-}" ]]; then
  exit 0
fi

# Cargo names the executable it built, wherever the target directory is.
proxyd="$("${CARGO:-cargo}" build --message-format=json-render-diagnostics \
  -p trogon-sandbox-egress-proxy --bin trogon-sandbox-egress-proxyd |
  sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' | tail -n 1)"
if [[ ! -x "$proxyd" ]]; then
  echo "cargo reported no trogon-sandbox-egress-proxyd executable" >&2
  exit 1
fi
echo "SANDBOX_EGRESS_PROXYD=$proxyd" >>"$NEXTEST_ENV"
