#!/usr/bin/env bash
set -euo pipefail

unset DURABLE_NATS_E2E DURABLE_WORKER_RECOVERY_NATS_URL DURABLE_PYTHON_E2E_NATS_URL
component_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
receipt_dir=${DURABLE_RELEASE_RECEIPT_DIR:-"$component_root/target/durable-release-gate"}
mkdir -p "$receipt_dir/logs"
receipt="$receipt_dir/receipt.md"
commit=$(git -C "$component_root" rev-parse --verify HEAD 2>/dev/null || printf 'unavailable')
failed=0

cat > "$receipt" <<EOF
# durable-nats offline gate

- Commit: $commit
- Started: $(date -u +%Y-%m-%dT%H:%M:%SZ)

| Gate | Result | Log |
| --- | --- | --- |
EOF

run_gate() {
    local name=$1 log_name=$2 directory=$3
    shift 3
    local log="logs/$log_name.log"
    local result=PASS
    if (cd "$component_root/$directory" && "$@") > "$receipt_dir/$log" 2>&1; then
        :
    else
        result="FAIL ($?)"
        failed=1
    fi
    printf '| %s | %s | [%s](%s) |\n' "$name" "$result" "$log" "$log" >> "$receipt"
}

# shellcheck disable=SC2329 # Invoked by run_gate.
typescript_suite() {
    pnpm test --maxWorkers=2 &&
        pnpm run typecheck &&
        pnpm run build &&
        pnpm run typecheck:samples &&
        pnpm run typecheck:fixtures
}

# shellcheck disable=SC2329 # Invoked by run_gate.
python_suite() {
    uv run --offline --extra dev pytest &&
        uv run --offline --extra dev python -m compileall -q src
}

run_gate "server format" server-format . cargo fmt --all -- --check
run_gate "engine focused tests" engine-focused . cargo test --offline \
    --test pipeline_fault_test --test task_state_machine_test \
    --test handler_contract_test --test wire_format_test --test conformance_fixtures_test \
    --test wire_vectors_test --test wire_transport_vectors_test
run_gate "Rust SDK focused tests" rust-sdk-focused sdks/rust/durable-nats-sdk \
    cargo test --offline --lib --test connect_request_deadline_test \
    --test handle_deadline_test --test local_backend_test --test replay_safety_test --test wire_test --test wire_vectors_test
run_gate "TypeScript suite and typechecks" typescript sdks/ts typescript_suite
run_gate "Python suite and compile" python sdks/python python_suite
run_gate "Elixir wire vectors" elixir-wire sdks/elixir/durable_nats_sdk mix test test/durable_nats/wire_vectors_test.exs

printf '\n- Finished: %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" >> "$receipt"
if [[ "$failed" == 0 ]]; then
    printf 'Offline durable-nats gate passed. Receipt: %s\n' "$receipt"
else
    printf 'Offline durable-nats gate failed. Receipt: %s\n' "$receipt" >&2
fi
exit "$failed"
