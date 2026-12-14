#!/usr/bin/env bash
# Run the README recovery quickstart against a real NATS JetStream broker.
#
# Optional environment:
#   HTTP_ADDR  Address for the temporary connect-serve process.

set -Eeuo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
SDK_DIR="${ROOT_DIR}/sdks/rust/durable-nats-sdk"
EXAMPLE_BIN="${SDK_DIR}/target/debug/examples/recovery_quickstart"
SERVER_BIN="${ROOT_DIR}/target/debug/durable-nats"
ORDER_ID="order-42"
APPROVAL_ID="${ORDER_ID}-approval"

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/durable-recovery-quickstart.XXXXXX")"
LEDGER_DIR="${TMP_ROOT}/ledger"
NATS_CONTAINER=""
SERVER_PID=""
WORKER_A_PID=""
WORKER_B_PID=""
WORKER_A_PROCESS_ID=""

cleanup() {
    local status=$?
    trap - EXIT

    for pid in "${WORKER_B_PID}" "${WORKER_A_PID}" "${SERVER_PID}"; do
        if [[ -n "${pid}" ]] && kill -0 "${pid}" 2>/dev/null; then
            kill -KILL "${pid}" 2>/dev/null || true
        fi
    done
    if [[ -n "${NATS_CONTAINER}" ]]; then
        docker rm -f "${NATS_CONTAINER}" >/dev/null 2>&1 || true
    fi

    if [[ ${status} -ne 0 ]]; then
        for log in server worker-a worker-b; do
            if [[ -f "${TMP_ROOT}/${log}.log" ]]; then
                printf '\n--- %s log ---\n' "${log}" >&2
                cat "${TMP_ROOT}/${log}.log" >&2
            fi
        done
    fi

    rm -rf "${TMP_ROOT}"
    exit "${status}"
}
trap cleanup EXIT

require_command() {
    if ! command -v "$1" >/dev/null 2>&1; then
        printf 'required command not found: %s\n' "$1" >&2
        exit 1
    fi
}

wait_for_http() {
    for ((attempt = 0; attempt < 150; attempt++)); do
        if curl -sS -o /dev/null \
            -X POST "http://${HTTP_ADDR}/durable_nats.v1.PromiseService/Get" \
            -H 'Content-Type: application/json' \
            -d '{}' 2>/dev/null; then
            return 0
        fi
        if ! kill -0 "${SERVER_PID}" 2>/dev/null; then
            printf 'durable-nats server exited before becoming ready\n' >&2
            return 1
        fi
        sleep 0.2
    done
    printf 'timed out waiting for durable-nats HTTP at %s\n' "${HTTP_ADDR}" >&2
    return 1
}

require_command cargo
require_command curl
require_command docker
require_command python3

printf 'Building the server and Rust recovery example...\n'
(cd "${ROOT_DIR}" && cargo build --locked --bin durable-nats)
(cd "${SDK_DIR}" && cargo build --locked --example recovery_quickstart)

if [[ -z "${HTTP_ADDR:-}" ]]; then
    HTTP_PORT="$(python3 - <<'PY'
import socket
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    print(sock.getsockname()[1])
PY
)"
    HTTP_ADDR="127.0.0.1:${HTTP_PORT}"
fi

NATS_CONTAINER="durable-recovery-smoke-$$"
printf 'Starting NATS JetStream in Docker...\n'
docker run -d --rm \
    --name "${NATS_CONTAINER}" \
    -p 127.0.0.1::4222 \
    nats:2.14.6 -js >/dev/null

NATS_LOGS=""
for ((attempt = 0; attempt < 100; attempt++)); do
    NATS_LOGS="$(docker logs "${NATS_CONTAINER}" 2>&1 || true)"
    if [[ "${NATS_LOGS}" == *"Server is ready"* ]]; then
        break
    fi
    if [[ "$(docker inspect -f '{{.State.Running}}' "${NATS_CONTAINER}" 2>/dev/null || true)" != "true" ]]; then
        printf 'NATS container exited during startup\n' >&2
        exit 1
    fi
    sleep 0.1
done
if [[ "${NATS_LOGS}" != *"Server is ready"* ]]; then
    printf 'timed out waiting for NATS to become ready\n' >&2
    exit 1
fi

NATS_PORT="$(docker port "${NATS_CONTAINER}" 4222/tcp | awk -F: 'NR == 1 {print $NF}')"
if [[ -z "${NATS_PORT}" ]]; then
    printf 'could not determine the NATS host port\n' >&2
    exit 1
fi
NATS_URL="nats://127.0.0.1:${NATS_PORT}"

printf 'Starting durable-nats against %s...\n' "${NATS_URL}"
"${SERVER_BIN}" connect-serve \
    --nats-url "${NATS_URL}" \
    --http-addr "${HTTP_ADDR}" \
    --partitions 1 \
    --retry-ttl 500 \
    >"${TMP_ROOT}/server.log" 2>&1 &
SERVER_PID=$!
wait_for_http

printf 'Starting worker-a and waiting for its committed reservation...\n'
"${EXAMPLE_BIN}" worker worker-a \
    --order-id "${ORDER_ID}" \
    --ledger "${LEDGER_DIR}" \
    --nats-url "${NATS_URL}" \
    --http-url "http://${HTTP_ADDR}" \
    --start-order \
    >"${TMP_ROOT}/worker-a.log" 2>&1 &
WORKER_A_PID=$!
WORKER_A_PROCESS_ID="${WORKER_A_PID}"

"${EXAMPLE_BIN}" wait-for "${ORDER_ID}/0" resolved \
    --timeout-secs 30 \
    --nats-url "${NATS_URL}" \
    --http-url "http://${HTTP_ADDR}"
"${EXAMPLE_BIN}" wait-for "${APPROVAL_ID}" pending \
    --timeout-secs 30 \
    --nats-url "${NATS_URL}" \
    --http-url "http://${HTTP_ADDR}"

if ! kill -0 "${WORKER_A_PID}" 2>/dev/null; then
    printf 'worker-a exited before the reservation was committed\n' >&2
    exit 1
fi
printf 'Reservation child is resolved. Stopping worker-a (pid %s).\n' "${WORKER_A_PROCESS_ID}"
kill -KILL "${WORKER_A_PID}"
wait "${WORKER_A_PID}" 2>/dev/null || true
WORKER_A_PID=""

printf 'Approving while no worker is running...\n'
"${EXAMPLE_BIN}" approve "${APPROVAL_ID}" \
    --approved-by release-manager \
    --nats-url "${NATS_URL}" \
    --http-url "http://${HTTP_ADDR}"
"${EXAMPLE_BIN}" wait-for "${ORDER_ID}" pending \
    --timeout-secs 5 \
    --nats-url "${NATS_URL}" \
    --http-url "http://${HTTP_ADDR}"

printf 'Starting replacement worker-b...\n'
"${EXAMPLE_BIN}" worker worker-b \
    --order-id "${ORDER_ID}" \
    --ledger "${LEDGER_DIR}" \
    --nats-url "${NATS_URL}" \
    --http-url "http://${HTTP_ADDR}" \
    >"${TMP_ROOT}/worker-b.log" 2>&1 &
WORKER_B_PID=$!

if [[ "${WORKER_B_PID}" == "${WORKER_A_PROCESS_ID}" ]]; then
    printf 'worker-a and worker-b did not run as distinct processes\n' >&2
    exit 1
fi

RESULT="$("${EXAMPLE_BIN}" await-result "${ORDER_ID}" \
    --timeout-secs 45 \
    --nats-url "${NATS_URL}" \
    --http-url "http://${HTTP_ADDR}")"
printf '%s\n' "${RESULT}"

kill -TERM "${WORKER_B_PID}" 2>/dev/null || true
wait "${WORKER_B_PID}" 2>/dev/null || true
WORKER_B_PID=""

python3 - "${LEDGER_DIR}/reservations.jsonl" "${WORKER_A_PROCESS_ID}" "${ORDER_ID}" "${RESULT}" <<'PYTHON'
import json
import sys
from pathlib import Path

ledger, pid, order_id, result = sys.argv[1:]
entries = [json.loads(line) for line in Path(ledger).read_text().splitlines()]
receipt = {
    "orderId": order_id,
    "reservationId": f"{order_id}-reservation",
    "workerId": "worker-a",
    "pid": int(pid),
}
if len(entries) == 1:
    key = entries[0].get("providerKey")
    if not key or not key.startswith("dn1_"):
        sys.exit("missing provider key")
    receipt["providerKey"] = key
if entries != [receipt]:
    sys.exit(f"expected one reservation from the original worker, found {entries!r}")
expected = {
    "orderId": order_id,
    "reservationId": receipt["reservationId"],
    "reservedBy": "worker-a",
    "approvedBy": "release-manager",
}
if json.loads(result) != expected:
    sys.exit(f"unexpected order confirmation: {result}")
print(f"Ledger record: {json.dumps(receipt)}")
PYTHON

printf 'PASS: worker-a committed the only reservation; worker-b completed the order after offline approval.\n'

python3 "${SCRIPT_DIR}/recovery_crash.py" \
    "${EXAMPLE_BIN}" "${TMP_ROOT}" "${NATS_URL}" "http://${HTTP_ADDR}"
