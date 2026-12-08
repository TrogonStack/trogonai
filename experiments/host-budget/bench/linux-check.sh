#!/usr/bin/env bash
# Linux verification and benchmarks, run on the host itself (cgroup isolation through
# systemd user scopes). The supervisor backend needs a private procfs where /proc uses
# hidepid, so its pass runs in an unprivileged user + PID namespace.
set -euo pipefail
cd "$(dirname "$0")/.."
tag=${1:-linux}
# Benchmark arms and repetitions, e.g. ARMS="slots jobserver hybrid" REPEAT=3. A variable that
# is set but empty means none (SCENARIOS= runs only the tests); unset means the default.
read -ra arms <<<"${ARMS-free slots split jobserver}"
repeat=${REPEAT:-2}
read -ra scenarios <<<"${SCENARIOS-quick batch}"
# A target dir of our own: a synced ./target may be another machine's build-cache symlink,
# and a cache's pruning would delete the daemon binary mid-benchmark.
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/.cache/host-budget-target}
# The daemon is the trogon-host-budget crate in rsworkspace.
crate=(--manifest-path ../../rsworkspace/Cargo.toml -p trogon-host-budget)
if [[ ${TESTS:-1} == 1 ]]; then
  cargo clippy --locked "${crate[@]}" --all-targets -- -D warnings
  cargo test --locked --release "${crate[@]}"
  HOSTBUDGET_TEST_ISOLATION=supervisor \
    unshare --user --map-current-user --pid --fork --mount-proc cargo test --locked --release "${crate[@]}"
  python3 -B bench/test_concurrent_builds.py
fi
if [[ ${#scenarios[@]} == 0 || ${#arms[@]} == 0 ]]; then
  exit 0
fi
cargo build --locked --release "${crate[@]}"
built=$CARGO_TARGET_DIR/release/trogon-host-budget
# Benchmark a copy: a build cache may prune the target dir while the benchmark runs.
bin=$(mktemp -d)/host-budget
cp "$built" "$bin"
mkdir -p bench/results
for scenario in "${scenarios[@]}"; do
  case $scenario in
    quick) n=4 ;;
    batch) n=8 ;;
    mixed) n=6 ;;
  esac
  python3 bench/concurrent_builds.py --bin "$bin" --scenario "$scenario" --builds "$n" \
    --repeat "$repeat" --arms "${arms[@]}" --out "bench/results/$tag-$scenario-n$n.json"
done
