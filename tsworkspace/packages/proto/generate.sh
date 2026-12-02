#!/usr/bin/env bash
set -euo pipefail

buf="${1:-buf}"
template="${2:-buf.gen.yaml}"
cd "$(dirname "$0")"

"$buf" generate --template "$template"

if [[ -f src/gen/google/type/money_pb.ts ]]; then
  unlink src/gen/google/type/money_pb.ts
fi
