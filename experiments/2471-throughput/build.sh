#!/usr/bin/env bash
# Builds the driver and copies it with the read-tool component out of target/ (mbx may gc target dirs).
set -euo pipefail
mise run --skip-tools harness:component-workspace-read-tool >/dev/null 2>&1 || mise run --skip-tools harness:component-workspace-read-tool
(cd rsworkspace && env CARGO_PROFILE_RELEASE_DEBUG=line-tables-only CARGO_PROFILE_RELEASE_STRIP=false CARGO_PROFILE_RELEASE_LTO=false CARGO_BUILD_JOBS=16 \
  cargo build --release -p trogonai-harness-tool-roles --example throughput --example throughput_jemalloc 2>&1 | grep -E "^error|Finished" -A10)
B=experiments/2471-throughput/bin; mkdir -p $B
cp rsworkspace/target/release/examples/throughput rsworkspace/target/release/examples/throughput_jemalloc $B/
cp rsworkspace/target/components/trogonai-workspace-read-tool.wasm $B/read-tool.wasm
ls -la $B
