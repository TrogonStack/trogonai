#!/usr/bin/env bash
# Use only local binaries, cached images, an isolated NATS account and a new kind cluster.
set -euo pipefail
set +x
umask 077
if [[ -n "${REPORT_REHEARSAL_PORT+x}" ]]; then
  echo 'Use REPORT_ROUTE_PORT and a signed Scheduler deployment' >&2
  exit 2
fi
root="$(git rev-parse --show-toplevel)"
cd "$root"
mode="${1:-both}"
case "$mode" in both|wasmcloud|kubernetes) ;; *) exit 2 ;; esac
for cmd in docker jq openssl nats-server node python3 curl; do command -v "$cmd" >/dev/null; done
[[ "$mode" == kubernetes ]] || command -v wash >/dev/null
if [[ "$mode" != wasmcloud ]]; then
  command -v kind >/dev/null
  command -v kubectl >/dev/null
fi
[[ "$(docker context show)" == default && "${DOCKER_HOST:-unix:///var/run/docker.sock}" == unix://* ]]
[[ "$(docker context inspect default --format '{{.Endpoints.docker.Host}}')" == unix://* ]]
provider_images="$root/projects/verification-platform/integrations/provider-images.json"
registry_image="$(jq -er '.registry' "$provider_images")"
kind_node_image="$(jq -er '.kind_node' "$provider_images")"
alpine_image="$(jq -er '.alpine' "$provider_images")"
bin="$root/rsworkspace/target/debug"
components="$root/rsworkspace/target/components/sandbox-wasmcloud"
app="report$(openssl rand -hex 6)"
state="$(mktemp -d)"
pids=()
registry_container=""
cluster=""
image=""
cleanup() {
  set +e
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null; done
  if [[ -n "$cluster" ]]; then kind delete cluster --name "$cluster" --kubeconfig "$KUBECONFIG" >/dev/null 2>&1; fi
  if [[ -n "$image" ]]; then docker image rm "$image" >/dev/null 2>&1; fi
  if [[ -n "$registry_container" ]]; then docker stop --time 1 "$registry_container" >/dev/null 2>&1; fi
  rm -rf -- "$state"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
trap 'echo "Local report check failed at line $LINENO" >&2' ERR
read -r nats_port http_port registry_port < <(python3 - <<'PY'
import socket
ports = [socket.socket() for _ in range(3)]
for s in ports:
    s.bind(("127.0.0.1", 0))
print(*(s.getsockname()[1] for s in ports))
PY
)
for var in $(compgen -e); do
  case "$var" in NATS_*|SANDBOX_*|OTEL_*|WASH_*|KUBE*|KIND_*|RUST_LOG) unset "$var" ;; esac
done
export NATS_URL="nats://127.0.0.1:$nats_port" NATS_TLS_DISABLED=true
export SANDBOX_NATS_URL="$NATS_URL" SANDBOX_QUOTA_BACKEND=in-memory SANDBOX_IDEMPOTENCY_BACKEND=in-memory
export SANDBOX_INSECURE_DEV=true SANDBOX_JETSTREAM_REPLICAS=1
export KUBECONFIG="$state/kubeconfig" DOCKER_CONFIG="$state/docker" KIND_EXPERIMENTAL_PROVIDER=docker
mkdir "$DOCKER_CONFIG"
printf '{}\n' >"$DOCKER_CONFIG/config.json"
nats-server -js -a 127.0.0.1 -p "$nats_port" --name "verification-live-$app" --store_dir "$state/nats" >"$state/nats.log" 2>&1 &
pids+=("$!")
sleep 1
kill -0 "${pids[0]}"
scheduler_args=()
route_file=""
if [[ -n "${REPORT_ROUTE_PORT+x}" || -n "${REPORT_TARGET_ROOT+x}" ]]; then
  [[ "$REPORT_ROUTE_PORT" =~ ^[1-9][0-9]{0,4}$ && "$REPORT_ROUTE_PORT" -le 65535 ]]
  [[ -n "$REPORT_PROJECT" && -n "$REPORT_INCARNATION" ]]
  [[ -n "$REPORT_TARGET_ROOT" && -d "$REPORT_TARGET_ROOT/scheduler" ]]
  target_root="$(cd "$REPORT_TARGET_ROOT" && pwd -P)"
  route_file="$state/route.json"
  curl -q --noproxy '*' -fsS --max-time 10 "http://127.0.0.1:$REPORT_ROUTE_PORT/api/project" |
    jq -e --arg project "$REPORT_PROJECT" --arg incarnation "$REPORT_INCARNATION" \
      --arg root "$target_root" --argjson port "$REPORT_ROUTE_PORT" '
      select(.mode == "operator" and .project == $project and .incarnation == $incarnation
          and .progress.stage == "complete" and .progress.position == .position and .busy == false
          and .target.phase == "routed" and .route_expired == false and .target_unavailable == false)
      | {port: $port, root: $root, pin: {project, incarnation, position, generation: .target.generation,
          artifact: .target.artifact_ref, deployment: .target.deployment_ref, expires_at: .target.expires_at}}' >"$route_file"
  scheduler_args=(--verified-route "$route_file")
elif [[ -n "${REPORT_PROJECT+x}" || -n "${REPORT_INCARNATION+x}" ]]; then
  echo 'Missing route for the selected project' >&2
  exit 2
fi
"$bin/t3code-scheduler" "${scheduler_args[@]}" >"$state/scheduler.log" 2>&1 &
pids+=("$!")
# shellcheck source=.config/mise/lib/sandbox-dispatch-keys.sh
source "$root/.config/mise/lib/sandbox-dispatch-keys.sh"
"$bin/trogon-sandbox-broker" --metrics-addr 127.0.0.1:0 >"$state/broker.log" 2>&1 &
pids+=("$!")
unset SANDBOX_DISPATCH_SIGNING_KEY
registry="127.0.0.1:$registry_port"
run_report() {
  local provider="$1" digest="$2" request="$state/$1-request.json" receipt="$state/$1.json"
  for pid in "${pids[@]}"; do kill -0 "$pid"; done
  (cd tsworkspace/packages/proto && node test/verification-schedule-report.mjs \
    "$app" "$provider" "$digest" "$registry_port" "$state/$provider-comparison.json" "$route_file") >"$request"
  test -s "$request"
  "$bin/trogon-verification" --project "$app" report-live "$request" >"$receipt"
  jq '{schedule_id, occurrence_sequence, state: .view.state, profile: .view.spec.profile, result: .view.result_ref, cleanup: .view.cleanup_receipt, diagnostic: .view.diagnostic}' "$receipt"
  jq -e '.view.state == "completed" and (.view.cleanup_receipt | length == 64) and (.view.result_ref | length == 64)' "$receipt" >/dev/null
  "$bin/trogon-verification" --project "$app" report-live "$request" | cmp - "$receipt"
  if [[ -n "${REPORT_ARCHIVE_DIR:-}" ]]; then
    mkdir -p "$REPORT_ARCHIVE_DIR"
    if [[ -n "$route_file" ]]; then
      (set -o noclobber; jq --slurpfile route "$state/$provider-comparison.json" '. + {comparison: $route[0]}' "$receipt" >"$REPORT_ARCHIVE_DIR/$provider.json")
    else
      (set -o noclobber; cat "$receipt" >"$REPORT_ARCHIVE_DIR/$provider.json")
    fi
  fi
}
if [[ "$mode" != kubernetes ]]; then
  echo 'Starting local wasmCloud report' >&2
  registry_container="$(docker run -d --rm --pull never -p "127.0.0.1:$registry_port:5000" -e REGISTRY_STORAGE_DELETE_ENABLED=true "$registry_image")"
  for attempt in {1..20}; do
    if curl -fsS --max-time 2 "http://$registry/v2/" >/dev/null 2>&1; then break; fi
    if [[ "$attempt" -eq 20 ]]; then exit 1; fi
    sleep 1
  done
  wash oci push --insecure "$registry/trogon-sandbox/hello-guest:local" \
    "$components/trogon-sandbox-wasmcloud-guest-hello.wasm" >"$state/publish.log" 2>&1
  guest_digest="$(curl -fsSI -H 'Accept: application/vnd.oci.image.manifest.v1+json' \
    "http://$registry/v2/trogon-sandbox/hello-guest/manifests/local" | tr -d '\r' | awk 'tolower($1)=="docker-content-digest:" {sub(/^sha256:/, "", $2);print $2}')"
  wash host --scheduler-nats-url "$NATS_URL" --data-nats-url "$NATS_URL" --host-group "$app" \
    --http-addr "127.0.0.1:$http_port" --allow-insecure-registries >"$state/wash.log" 2>&1 &
  pids+=("$!")
  sleep 2
  "$bin/trogon-sandbox-wasmcloud-worker" --control nats --host-nats-url "$NATS_URL" --host-group "$app" \
    --publish-registry "$registry/trogon-sandbox" --guest-registry-allow "$registry" --ingress-url "http://127.0.0.1:$http_port" \
    --namespace "$app" --runner-dir "$components" --dispatch-ledger-file "$state/ledger.db" \
    --metrics-addr 127.0.0.1:0 >"$state/wasmcloud.log" 2>&1 &
  pids+=("$!")
  sleep 12
  run_report wasmcloud "$guest_digest"
fi
if [[ "$mode" != wasmcloud ]]; then
  echo 'Starting local kind container report' >&2
  docker image inspect "$kind_node_image" "$alpine_image" >/dev/null
  clusters="$(kind get clusters)"
  if grep -Fxq "$app" <<<"$clusters"; then exit 1; fi
  cluster="$app"
  kind create cluster --name "$cluster" --kubeconfig "$KUBECONFIG" --image "$kind_node_image" --wait 90s
  [[ "$(kubectl config current-context)" == "kind-$cluster" ]]
  [[ "$(kubectl config view --minify -o jsonpath='{.clusters[0].cluster.server}')" == https://127.0.0.1:* ]]
  kubectl create namespace "$app" >/dev/null
  kubectl create serviceaccount sandbox-agent -n "$app" >/dev/null
  kubectl create -f - >/dev/null <<YAML
apiVersion: node.k8s.io/v1
kind: RuntimeClass
metadata:
  name: report-runc
handler: runc
YAML
  image="$registry/trogon-sandbox/report:$app"
  docker tag "$alpine_image" "$image"
  kind load docker-image --name "$cluster" "$image"
  node="$cluster-control-plane"
  container_digest="$(docker exec "$node" ctr -n k8s.io images ls "name==$image" | awk 'NR==2 {sub(/^sha256:/, "", $3);print $3}')"
  [[ "$container_digest" =~ ^[0-9a-f]{64}$ ]]
  docker exec "$node" ctr -n k8s.io images tag "$image" "$registry/trogon-sandbox/report@sha256:$container_digest" >/dev/null
  "$bin/trogon-sandbox-k8s-worker" --k8s-namespace "$app" --service-account sandbox-agent --runtime-class report-runc \
    --image "$image" --worker-identity "$app" --dispatch-state-dir "$state/k8s" \
    --metrics-addr 127.0.0.1:0 >"$state/kubernetes.log" 2>&1 &
  pids+=("$!")
  sleep 12
  run_report kubernetes "$container_digest"
  kubectl wait --for=delete job --all --namespace "$app" --timeout=45s
fi
if [[ -n "${REPORT_DASHBOARD_PORT:-}" && "$mode" == both ]]; then
  incarnation="$("$bin/trogon-verification" --project "$app" init | jq -er .incarnation)"
  "$bin/trogon-verification" --project "$app" --incarnation "$incarnation" dashboard --port "$REPORT_DASHBOARD_PORT" \
    --report-receipt "$state/wasmcloud.json" --report-receipt "$state/kubernetes.json"
fi
