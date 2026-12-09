#!/usr/bin/env bash
# Load-test trogon-gateway's Linear webhook route: glibc (--no-default-features) vs jemalloc (default).
# Run from the repo root on Linux (omarchy1). Output: ../results/<host>-<time>-gateway.tsv
set -euo pipefail
ROOT=$(pwd); HERE=$ROOT/experiments/tokio-allocator/gateway
REPEAT=${REPEAT:-3}; SECS=${SECS:-15}; CONNS=${CONNS:-64}; SIZES=${SIZES:-6 100}
WORKERS=${WORKERS:-4}; GW_CPUS=${GW_CPUS:-0-3}; LOAD_CPUS=${LOAD_CPUS:-4-11}; NATS_CPUS=${NATS_CPUS:-12-15}
SECRET=bench-linear-secret; PORT=18480; NPORT=14322; OPORT=14318
BIN=$HERE/bin; WORK=$(mktemp -d /dev/shm/gwbench.XXXX); trap 'pkill -P $$ || true; rm -rf "$WORK"' EXIT
mkdir -p "$BIN"
(cd rsworkspace
 cargo build --release -q -p trogon-gateway --no-default-features && cp target/release/trogon-gateway "$BIN/system"
 cargo build --release -q -p trogon-gateway && cp target/release/trogon-gateway "$BIN/jemalloc")
(cd "$HERE/loadgen" && cargo build --release -q && cp target/release/gateway-loadgen "$BIN/loadgen")
cat > "$WORK/gateway.toml" <<TOML
[sources.linear.integrations.primary.webhook]
webhook_secret = "$SECRET"
TOML
taskset -c "$LOAD_CPUS" python3 "$HERE/otlp_sink.py" $OPORT & # OTLP sink for the whole run
for kb in $SIZES; do python3 "$HERE/make_body.py" "$kb" "$WORK/body$kb.json"; done

wait_http() { for _ in $(seq 1 300); do curl -fs "$1" >/dev/null 2>&1 && return 0; sleep 0.1; done; echo "timeout: $1" >&2; return 1; }

out=${OUT:-$HERE/../results/$(hostname -s)-$(date +%Y%m%d-%H%M%S)-gateway.tsv}
echo -e "allocator\tpayload_kb\tconns\trps\tp50_ms\tp99_ms\tcpu_ms_per_1k\tmax_rss_mb\tnon2xx\tjs_msgs\trep\tload1" > "$out"
arms=(system jemalloc)
for rep in $(seq 1 "$REPEAT"); do for kb in $SIZES; do for i in 0 1; do
  a=${arms[$(( (i + rep) % 2 ))]}
  rm -rf "$WORK/js"; mkdir -p "$WORK/js"
  taskset -c "$NATS_CPUS" nats-server -js -sd "$WORK/js" -p $NPORT -m 18222 >/dev/null 2>&1 & nats=$!
  wait_http http://127.0.0.1:18222/healthz
  NATS_URL=127.0.0.1:$NPORT NATS_TLS_DISABLED=true TROGON_GATEWAY_PORT=$PORT TOKIO_WORKER_THREADS=$WORKERS \
    TROGON_LOG_DIR=$WORK/logs OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:$OPORT \
    taskset -c "$GW_CPUS" "$BIN/$a" serve --config "$WORK/gateway.toml" >"$WORK/gw.log" 2>&1 & gw=$!
  wait_http http://127.0.0.1:$PORT/-/readiness
  url=http://127.0.0.1:$PORT/sources/linear/primary/webhook
  read -r rps p50 p99 total non200 gw_cpu_ms < <(taskset -c "$LOAD_CPUS" "$BIN/loadgen" "$url" "$SECRET" "$WORK/body$kb.json" "$CONNS" 3 "$SECS" $gw "$(getconf CLK_TCK)")
  rss=$(awk '/VmHWM/{print $2/1024}' /proc/$gw/status)
  msgs=$(curl -s "http://127.0.0.1:18222/jsz" | python3 -c "import json,sys; print(json.load(sys.stdin)['messages'])")
  kill $gw $nats; wait $gw $nats 2>/dev/null || true
  cpu=$(awk -v d="$gw_cpu_ms" -v n="$total" 'BEGIN{printf "%.1f", n ? d*1000/n : 0}')
  load=$(cut -d' ' -f1 /proc/loadavg)
  echo -e "$a\t$kb\t$CONNS\t$rps\t$p50\t$p99\t$cpu\t$rss\t$non200\t$msgs\t$rep\t$load" | tee -a "$out"
  if [ "$non200" != 0 ]; then echo "non-2xx responses; gateway log tail:" >&2; tail -5 "$WORK/gw.log" | cut -c1-400 >&2; fi
done; done; done
