#!/usr/bin/env bash
# nextest run wrapper: runs one test only while it holds one of TROGON_ENGINE_SLOTS (default 4) lock files that
# every nextest run of the same user shares, so overlapping suites together keep at most that many tests on
# the user's container engine (#2909). A nextest test group caps only its own run.
#
# Rootless engines are per user, so the slots live in the user's runtime dir. A runner that starts tests in
# separate containers must mount TROGON_ENGINE_SLOT_DIR into each of them, or set it to a path they share.
# Without flock (macOS) the test runs unlimited.
set -u

slots="${TROGON_ENGINE_SLOTS:-4}"
dir="${TROGON_ENGINE_SLOT_DIR:-${XDG_RUNTIME_DIR:-/tmp}/trogon-engine-slots}"
if ! command -v flock >/dev/null || ! mkdir -p "$dir"; then
  exec "$@"
fi

while :; do
  for ((i = 0; i < slots; i++)); do
    exec 9>>"$dir/slot-$i"
    if flock --nonblock 9; then
      # The test gets no copy of fd 9, so a process it leaks cannot keep the slot after this wrapper exits.
      "$@" 9>&-
      rc=$?
      exec 9>&-
      # Die from the test's signal, so nextest reports the signal and not an exit code.
      if ((rc > 128)); then
        trap - "$((rc - 128))"
        kill -"$((rc - 128))" "$$"
      fi
      exit "$rc"
    fi
    exec 9>&-
  done
  sleep 0.2
done
