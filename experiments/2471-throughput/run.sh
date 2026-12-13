#!/usr/bin/env bash
# #2471 matrix. Usage: run.sh OUT_DIR SET   (run from the checkout root on the box)
set -u
out=$1; set_name=$2; mkdir -p "$out"
B=experiments/2471-throughput/bin
run() { # cores bin args...
  local cores=$1 bin=$2; shift 2
  local cpus="0-$((cores-1))"
  echo "+ cores=$cores bin=$bin $*" >&2
  taskset -c "$cpus" "$B/$bin" wasm=$B/read-tool.wasm "$@" 2>&1 | grep '^mode=' | sed "s/^/bin=$bin /"
}
case $set_name in
  baseline)   # current main, 4 cores and 16 cores, conc 1/4/16/64, 3 reps interleaved
    for rep in 1 2 3; do for cores in 4 16; do for c in 1 4 16 64; do
      run $cores throughput conc=$c secs=4 ; done; done; done ;;
  suspects)   # 4 cores, conc 1 and 16, one factor at a time, 3 reps interleaved
    for rep in 1 2 3; do for c in 1 16; do
      run 4 throughput conc=$c secs=4
      run 4 throughput conc=$c secs=4 mode=state
      run 4 throughput conc=$c secs=4 mode=admit
      run 4 throughput conc=$c secs=4 mode=describe
      run 4 throughput conc=$c secs=4 mode=missing
      run 4 throughput conc=$c secs=4 alloc=pooling
      run 4 throughput_jemalloc conc=$c secs=4
      run 4 throughput conc=$c secs=4 drive=join
      run 4 throughput conc=$c secs=4 workers=1
    done; done ;;
  scale)      # 16 cores: on-demand vs pooling allocator, conc 1/4/16/64, 3 reps interleaved
    for rep in 1 2 3; do for c in 1 4 16 64; do
      run 16 throughput conc=$c secs=4
      run 16 throughput conc=$c secs=4 alloc=pooling
    done; done ;;
  keep)       # 16 cores, pooling: memset instead of madvise for the first N bytes (0, 64 KiB, 1 MiB)
    for rep in 1 2 3; do for c in 4 16; do
      run 16 throughput conc=$c secs=4
      run 16 throughput conc=$c secs=4 alloc=pooling
      run 16 throughput conc=$c secs=4 alloc=pooling keep=65536
      run 16 throughput conc=$c secs=4 alloc=pooling keep=1048576
    done; done
    run 16 throughput conc=16 secs=6 alloc=pooling keep=1048576 profile=$out/flame-keep1m-c16.svg ;;
  profile)
    for c in 1 16; do
      run 4 throughput conc=$c secs=6 profile=$out/flame-c$c.svg
      run 4 throughput conc=$c secs=6 alloc=pooling profile=$out/flame-pool-c$c.svg
    done ;;
esac
