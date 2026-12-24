#!/usr/bin/env bash
# Demonstrate a stopped-broker JetStream snapshot restore with durable-nats.

set -Eeuo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"
SDK_DIR="${ROOT_DIR}/sdks/rust/durable-nats-sdk"
SERVER_BIN="${ROOT_DIR}/target/debug/durable-nats"
EXAMPLE_BIN="${SDK_DIR}/target/debug/examples/recovery_quickstart"
NATS_IMAGE="nats:2.14.6"
NATS_CONTAINER="durable-nats-restore-$$"
ORIGIN="restore-demo"
WORK=""
SERVER_PID=""
WORKER_PID=""

cleanup() {
    local status=$?
    trap - EXIT

    for pid in "${WORKER_PID}" "${SERVER_PID}"; do
        if [[ -n "${pid}" ]] && kill -0 "${pid}" 2>/dev/null; then
            kill -KILL "${pid}" 2>/dev/null || true
            wait "${pid}" 2>/dev/null || true
        fi
    done
    tool docker rm -f "${NATS_CONTAINER}" >/dev/null 2>&1 || true
    if [[ -n "${WORK}" && -d "${WORK}" ]]; then
        if [[ ${status} -ne 0 ]]; then
            for log in "${WORK}"/*.log; do
                [[ -f "${log}" ]] || continue
                printf '\n--- %s ---\n' "$(basename "${log}")" >&2
                cat "${log}" >&2
            done
        fi
        rm -rf "${WORK}"
    fi
    exit "${status}"
}
trap cleanup EXIT

require_command() {
    if ! command -v "$1" >/dev/null 2>&1; then
        printf 'required command not found: %s\n' "$1" >&2
        exit 1
    fi
}

tool() {
    mise exec -- "$@"
}

free_port() {
    tool node --input-type=module -e 'import net from "node:net"; const s = net.createServer(); s.listen(0, "127.0.0.1", () => { console.log(s.address().port); s.close(); });'
}

now_ms() {
    tool node --input-type=module -e 'process.stdout.write(String(Date.now()))'
}

wait_for_nats() {
    for ((attempt = 0; attempt < 150; attempt++)); do
        if tool nats -s "${NATS_URL}" server check connection >/dev/null 2>&1; then
            return 0
        fi
        if [[ "$(tool docker inspect -f '{{.State.Running}}' "${NATS_CONTAINER}" 2>/dev/null || true)" != "true" ]]; then
            printf 'NATS container exited during startup\n' >&2
            return 1
        fi
        sleep 0.1
    done
    printf 'timed out waiting for NATS\n' >&2
    return 1
}

wait_for_engine() {
    for ((attempt = 0; attempt < 150; attempt++)); do
        if tool curl -sS -o /dev/null \
            -X POST "${HTTP_URL}/durable_nats.v1.PromiseService/Get" \
            -H 'Content-Type: application/json' \
            -d '{}' 2>/dev/null; then
            return 0
        fi
        if ! kill -0 "${SERVER_PID}" 2>/dev/null; then
            printf 'durable-nats exited before opening the HTTP listener\n' >&2
            return 1
        fi
        sleep 0.1
    done
    printf 'timed out waiting for durable-nats\n' >&2
    return 1
}

start_engine() {
    "${SERVER_BIN}" connect-serve \
        --nats-url "${NATS_URL}" \
        --http-addr "127.0.0.1:${HTTP_PORT}" \
        --partitions 1 \
        --retry-ttl 500 \
        >"${WORK}/engine.log" 2>&1 &
    SERVER_PID=$!
    wait_for_engine
}

stop_engine() {
    kill -TERM "${SERVER_PID}" 2>/dev/null || true
    wait "${SERVER_PID}" 2>/dev/null || true
    SERVER_PID=""
}

start_worker() {
    local worker_id=$1
    local order_id=$2
    local ledger=$3
    local start_order=${4:-}

    local args=(
        worker "${worker_id}"
        --order-id "${order_id}"
        --ledger "${ledger}"
        --nats-url "${NATS_URL}"
        --http-url "${HTTP_URL}"
        --group "${ORIGIN}"
    )
    if [[ -n "${start_order}" ]]; then
        args+=(--start-order)
    fi
    "${EXAMPLE_BIN}" "${args[@]}" >"${WORK}/${worker_id}.log" 2>&1 &
    WORKER_PID=$!
}

stop_worker() {
    kill -TERM "${WORKER_PID}" 2>/dev/null || true
    wait "${WORKER_PID}" 2>/dev/null || true
    WORKER_PID=""
}

wait_for_promise() {
    "${EXAMPLE_BIN}" wait-for "$1" "$2" \
        --timeout-secs 45 \
        --nats-url "${NATS_URL}" \
        --http-url "${HTTP_URL}" \
        --group "${ORIGIN}"
}

await_result() {
    "${EXAMPLE_BIN}" await-result "$1" \
        --timeout-secs 45 \
        --nats-url "${NATS_URL}" \
        --http-url "${HTTP_URL}" \
        --group "${ORIGIN}"
}

approve() {
    "${EXAMPLE_BIN}" approve "$1" \
        --approved-by restore-demo \
        --nats-url "${NATS_URL}" \
        --http-url "${HTTP_URL}" \
        --group "${ORIGIN}"
}

require_command cargo
require_command curl
require_command docker
require_command jq
require_command nats
require_command node
require_command tar

cd "${ROOT_DIR}"
WORK="$(mktemp -d)"
printf 'Building the engine and recovery workflow example...\n'
if ! tool cargo build --locked --bin durable-nats >"${WORK}/build.log" 2>&1; then
    cat "${WORK}/build.log" >&2
    exit 1
fi
if ! (cd "${SDK_DIR}" && tool cargo build --locked --example recovery_quickstart) >>"${WORK}/build.log" 2>&1; then
    cat "${WORK}/build.log" >&2
    exit 1
fi
NATS_PORT="$(free_port)"
HTTP_PORT="$(free_port)"
NATS_URL="nats://127.0.0.1:${NATS_PORT}"
HTTP_URL="http://127.0.0.1:${HTTP_PORT}"
mkdir -p "${WORK}/data"

printf 'Starting an isolated NATS 2.14.6 broker...\n'
tool docker run -d \
    --name "${NATS_CONTAINER}" \
    --user "$(id -u):$(id -g)" \
    -p "127.0.0.1:${NATS_PORT}:4222" \
    -v "${WORK}/data:/data" \
    "${NATS_IMAGE}" -js -sd /data >/dev/null
wait_for_nats
start_engine

printf 'Running a workflow to completion...\n'
mkdir -p "${WORK}/completed-ledger"
start_worker worker-completed order-completed "${WORK}/completed-ledger" start
wait_for_promise order-completed/0 resolved
wait_for_promise order-completed-approval pending
approve order-completed-approval
COMPLETED_BEFORE="$(await_result order-completed)"
printf 'Completed before backup: %s\n' "${COMPLETED_BEFORE}"
stop_worker

printf 'Suspending a workflow on an external wait...\n'
mkdir -p "${WORK}/suspended-ledger"
start_worker worker-suspended order-suspended "${WORK}/suspended-ledger" start
wait_for_promise order-suspended/0 resolved
wait_for_promise order-suspended-approval pending
"${SERVER_BIN}" promises inspect order-suspended \
    --nats-url "${NATS_URL}" \
    --origin "${ORIGIN}" \
    --json >"${WORK}/inspect-before.json"
tool jq -e '.root.state == "pending" and .reason.kind == "approval"' \
    "${WORK}/inspect-before.json" >/dev/null
printf 'Suspended before backup: '
tool jq -c '{state: .root.state, reason: .reason.kind, action: .reason.action, waits: .reason.waitIds}' \
    "${WORK}/inspect-before.json"
stop_worker

printf 'Stopping writers and capturing broker storage...\n'
stop_engine
tool docker stop "${NATS_CONTAINER}" >/dev/null
BACKUP_START="$(now_ms)"
tool tar -C "${WORK}/data" -cf "${WORK}/jetstream.tar" .
BACKUP_MS=$(( $(now_ms) - BACKUP_START ))
BACKUP_SHA256="$(shasum -a 256 "${WORK}/jetstream.tar" | awk '{print $1}')"

printf 'Destroying broker state and restoring the snapshot...\n'
rm -rf "${WORK}/data"
mkdir -p "${WORK}/data"
if [[ -n "$(find "${WORK}/data" -mindepth 1 -print -quit)" ]]; then
    printf 'broker data directory was not empty after destruction\n' >&2
    exit 1
fi
RESTORE_START="$(now_ms)"
tool tar -C "${WORK}/data" -xf "${WORK}/jetstream.tar"
tool docker start "${NATS_CONTAINER}" >/dev/null
wait_for_nats
start_engine

printf 'Reading the completed run after restore...\n'
COMPLETED_AFTER="$(await_result order-completed)"
[[ "${COMPLETED_AFTER}" == "${COMPLETED_BEFORE}" ]]
printf 'Completed after restore: %s\n' "${COMPLETED_AFTER}"

"${SERVER_BIN}" promises inspect order-suspended \
    --nats-url "${NATS_URL}" \
    --origin "${ORIGIN}" \
    --json >"${WORK}/inspect-after.json"
tool jq -e '.root.state == "pending" and .reason.kind == "approval"' \
    "${WORK}/inspect-after.json" >/dev/null
printf 'Restored wait: '
tool jq -c '{state: .root.state, reason: .reason.kind, action: .reason.action, waits: .reason.waitIds}' \
    "${WORK}/inspect-after.json"

printf 'Resuming the restored workflow on a replacement worker...\n'
start_worker worker-resumed order-suspended "${WORK}/suspended-ledger"
sleep 1
approve order-suspended-approval
SUSPENDED_AFTER="$(await_result order-suspended)"
printf 'Suspended run completed after restore: %s\n' "${SUSPENDED_AFTER}"
stop_worker

RESERVATIONS="$(tool jq -s 'length' "${WORK}/suspended-ledger/reservations.jsonl")"
[[ "${RESERVATIONS}" == "1" ]]
STATUS_JSON="$("${SERVER_BIN}" status --nats-url "${NATS_URL}" --all --json)"
tool jq -e '.ready == true and .inventoryComplete == true and .consumers.count == 1' \
    <<<"${STATUS_JSON}" >/dev/null
RESTORE_MS=$(( $(now_ms) - RESTORE_START ))

printf 'Restored resources: '
printf '%s\n' "${STATUS_JSON}" | tool jq -c '{ready, inventoryComplete, originCount, consumers}'
printf 'Workflow stream: '
tool nats -s "${NATS_URL}" stream info WORKFLOW --json | tool jq -c '.config | {subjects, retention, storage, num_replicas, max_age, max_bytes, allow_msg_schedules, allow_direct, duplicate_window}'
printf 'State bucket stream: '
tool nats -s "${NATS_URL}" stream info KV_WORKFLOW_STATE --json | tool jq -c '.config | {subjects, retention, storage, num_replicas, max_age, max_bytes, max_msgs_per_subject, discard, allow_direct}'
printf 'Request consumer: '
tool nats -s "${NATS_URL}" consumer info WORKFLOW workflow-consumer-0 --json | tool jq -c '{name, config: {filter_subject: .config.filter_subject, ack_policy: .config.ack_policy, deliver_policy: .config.deliver_policy, max_ack_pending: .config.max_ack_pending, max_deliver: .config.max_deliver}}'
printf 'Backup archive sha256: %s\n' "${BACKUP_SHA256}"
printf 'Observed backup duration: %s ms\n' "${BACKUP_MS}"
printf 'Observed restore through verification duration: %s ms\n' "${RESTORE_MS}"
printf 'PASS: completed state survived, the external wait survived, and the restored run completed on a replacement worker.\n'
