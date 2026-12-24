#!/usr/bin/env bash
# Build host-budget, run its tests, then the concurrent-build comparison. Linux only (reads /proc).
set -euo pipefail
cd "$(dirname "$0")/.."
cargo test --locked --release
python3 -B bench/test_concurrent_builds.py
target_dir=$(cargo metadata --locked --no-deps --format-version 1 | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
mkdir -p bench/results
python3 bench/concurrent_builds.py --bin "$target_dir/release/host-budget" --out "bench/results/${1:-run}.json" "${@:2}"
