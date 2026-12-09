#!/usr/bin/env bash
# Build one binary per allocator and run the matrix REPEAT times, rotating allocator
# order each repeat so background load hits all of them alike. Output: results-<host>-<time>.tsv
set -euo pipefail
cd "$(dirname "$0")"
SECS=${SECS:-10}
REPEAT=${REPEAT:-3}
THREADS=${THREADS:-4 8}
SIZES=${SIZES:-40 400}
MODES=${MODES:-same cross tokio local}
mkdir -p bin
for a in system jemalloc mimalloc; do
  f=""; [ "$a" != system ] && f="--features $a"
  cargo build --release -q $f
  cp target/release/tokio-allocator-bench bin/$a
done
arms=(system jemalloc mimalloc)
[ "$(uname)" = Linux ] && arms+=(tcache) # the article's untried fallback: a bigger glibc tcache
run_arm() {
  case $1 in
    tcache) GLIBC_TUNABLES=glibc.malloc.tcache_count=1024 ./bin/system "${@:2}" | sed 's/^system/system+tcache1024/' ;;
    *) ./bin/$1 "${@:2}" ;;
  esac
}
out=${OUT:-results-$(hostname -s)-$(date +%Y%m%d-%H%M%S).tsv}
echo -e "allocator\tmode\tthreads\tpayload_kb\tops_per_s\tmb_per_s\tp50_us\tp99_us\tmax_rss_mb\trep\tload1" > "$out"
for rep in $(seq 1 "$REPEAT"); do
  for kb in $SIZES; do for mode in $MODES; do for t in $THREADS; do
    n=${#arms[@]}
    for i in $(seq 0 $((n - 1))); do
      a=${arms[$(( (i + rep) % n ))]}
      load=$(cut -d' ' -f1 /proc/loadavg 2>/dev/null || sysctl -n vm.loadavg | awk '{print $2}')
      echo -e "$(run_arm "$a" "$mode" "$t" "$kb" "$SECS")\t$rep\t$load" | tee -a "$out"
    done
  done; done; done
done
