#!/usr/bin/env bash
# Load-test trogon-egress-proxy: glibc (default build) vs jemalloc (--features jemalloc).
# Static policy file, cert files and a local JetStream for the audit records; the upstream
# is a local echo server on a non-TLS port, so the SNI check is skipped.
# The stream cases assume the proxy sets TCP_NODELAY (fix/egress-proxy-nodelay); without it
# every round trip over one segment stalls ~40 ms and the allocator does not matter.
# Run from the repo root on Linux (omarchy1). Output: ../results/<host>-<time>-egress.tsv
set -euo pipefail
ROOT=$(pwd); HERE=$ROOT/experiments/tokio-allocator/egress
REPEAT=${REPEAT:-3}; SECS=${SECS:-15}; CONNS=${CONNS:-64}; CASES=${CASES:-connect:1024 stream:16384}
WORKERS=${WORKERS:-4}; PROXY_CPUS=${PROXY_CPUS:-0-3}; LOAD_CPUS=${LOAD_CPUS:-4-11}; AUX_CPUS=${AUX_CPUS:-12-15}
PORT=18490; RPORT=18491; UPORT=18492; NPORT=14332; OPORT=14328
BIN=$HERE/bin; WORK=$(mktemp -d /dev/shm/egbench.XXXX); trap 'pkill -P $$ || true; rm -rf "$WORK"' EXIT
mkdir -p "$BIN"
(cd rsworkspace
 cargo build --release -q -p trogon-egress-proxy && cp target/release/trogon-egress-proxy "$BIN/system"
 # The jemalloc arm needs an allocator feature the crate does not ship; apply it for this build only.
 git -C "$ROOT" apply "$HERE/jemalloc-feature.patch"
 cargo build --release -q -p trogon-egress-proxy --features jemalloc || { git -C "$ROOT" apply -R "$HERE/jemalloc-feature.patch"; exit 1; }
 git -C "$ROOT" apply -R "$HERE/jemalloc-feature.patch"
 cp target/release/trogon-egress-proxy "$BIN/jemalloc"
 cargo build --release -q --manifest-path "$HERE/loadgen/Cargo.toml" && cp "$HERE/loadgen/target/release/egress-loadgen" "$BIN/loadgen")
printf '[agents.agent-1]\nallow = ["127.0.0.1:%s"]\n' $UPORT > "$WORK/policy.toml"
taskset -c "$AUX_CPUS" python3 "$HERE/../gateway/otlp_sink.py" $OPORT & # OTLP sink for the whole run
taskset -c "$AUX_CPUS" "$BIN/loadgen" echo $UPORT &

wait_for() { for _ in $(seq 1 300); do "$@" >/dev/null 2>&1 && return 0; sleep 0.1; done; echo "timeout: $*" >&2; return 1; }

out=${OUT:-$HERE/../results/$(hostname -s)-$(date +%Y%m%d-%H%M%S)-egress.tsv}
echo -e "allocator\tmode\tbytes\tconns\tops\tp50_ms\tp99_ms\tcpu_ms_per_1k\tmax_rss_mb\terrors\taudit_msgs\trep\tload1" > "$out"
arms=(system jemalloc)
for rep in $(seq 1 "$REPEAT"); do for case in $CASES; do for i in 0 1; do
  a=${arms[$(( (i + rep) % 2 ))]}; mode=${case%%:*}; bytes=${case##*:}
  rm -rf "$WORK/js"; mkdir -p "$WORK/js"
  "$BIN/loadgen" pki "$WORK" # fresh certificates: client SVIDs may live at most an hour
  taskset -c "$AUX_CPUS" nats-server -js -sd "$WORK/js" -p $NPORT -m 18232 >/dev/null 2>&1 & nats=$!
  wait_for curl -fs http://127.0.0.1:18232/healthz
  "$BIN/loadgen" provision 127.0.0.1:$NPORT
  NATS_TLS_DISABLED=true TOKIO_WORKER_THREADS=$WORKERS TROGON_LOG_DIR=$WORK/logs \
    OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:$OPORT \
    taskset -c "$PROXY_CPUS" "$BIN/$a" --listen 127.0.0.1:$PORT --readiness-listen 127.0.0.1:$RPORT \
      --policy-file "$WORK/policy.toml" --tls-cert "$WORK/server.pem" --tls-key "$WORK/server.key" \
      --client-ca "$WORK/ca.pem" --trust-domain bench.test --tenant bench --project bench --instance bench \
      --nats-url 127.0.0.1:$NPORT --non-tls-port $UPORT --max-connections 4096 >"$WORK/proxy.log" 2>&1 & proxy=$!
  # /readyz reports only the workload-identity profile, so wait for the listener instead.
  wait_for bash -c "exec 3<>/dev/tcp/127.0.0.1/$PORT" || { tail -20 "$WORK/proxy.log" | cut -c1-600; exit 1; }
  read -r ops p50 p99 total errors cpu_ms < <(taskset -c "$LOAD_CPUS" "$BIN/loadgen" load "$mode" 127.0.0.1:$PORT $UPORT "$WORK" \
    "$CONNS" "$bytes" 3 "$SECS" $proxy "$(getconf CLK_TCK)")
  rss=$(awk '/VmHWM/{print $2/1024}' /proc/$proxy/status)
  msgs=$(curl -s "http://127.0.0.1:18232/jsz" | python3 -c "import json,sys; print(json.load(sys.stdin)['messages'])")
  kill $proxy $nats; wait $proxy $nats 2>/dev/null || true
  cpu=$(awk -v d="$cpu_ms" -v n="$total" 'BEGIN{printf "%.1f", n ? d*1000/n : 0}')
  load=$(cut -d' ' -f1 /proc/loadavg)
  echo -e "$a\t$mode\t$bytes\t$CONNS\t$ops\t$p50\t$p99\t$cpu\t$rss\t$errors\t$msgs\t$rep\t$load" | tee -a "$out"
  if [ "$errors" != 0 ]; then echo "errors; proxy log tail:" >&2; tail -5 "$WORK/proxy.log" | cut -c1-400 >&2; fi
done; done; done
