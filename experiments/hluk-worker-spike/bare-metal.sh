#!/usr/bin/env bash
# run.sh probe and measure on a shared bare-metal KVM host, with the disk and the busiest cores out of the numbers:
# hluk's cache and every lease directory on tmpfs, the whole run pinned to CPUS, more iterations, and docker skipped
# (rootless podman is not a fair baseline). Runs from a checkout without .git, so ROOT is the current directory.
#   bare-metal.sh [CPUS]   default 2-15
set -uo pipefail

cpus=${1:-2-15}
shm=/dev/shm/hluk-bench
export ROOT=$PWD RUNNER_TEMP=$shm/tmp HLUK_CACHE_DIR=$shm/cache XDG_CACHE_HOME=$shm/xdg
export RUNS=${RUNS:-500} ITERATIONS=${ITERATIONS:-500} SKIP_DOCKER=1
mkdir -p "$RUNNER_TEMP" "$HLUK_CACHE_DIR" "$XDG_CACHE_HOME"
run=experiments/hluk-worker-spike/run.sh

# The probe's semantics rows are covered by CI; keep the host, the timing series and the parallel table.
taskset -c "$cpus" "$run" probe 2>"$RUNNER_TEMP/probe.err" | awk '
  /^### hluk .* CLI semantics/ { skip = 1; next }
  /^### / { skip = 0 }
  !skip'
taskset -c "$cpus" "$run" measure 2>"$RUNNER_TEMP/measure.err"
tail -3 "$RUNNER_TEMP/measure.err"
