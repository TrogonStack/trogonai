#!/usr/bin/env bash
# Run the same deterministic cases in the release receipt and conformance job.
set -euo pipefail
cd "$(dirname "$0")/.."
unset DURABLE_SIM_SEED DURABLE_SIM_SEED_START DURABLE_SIM_SEEDS DURABLE_SIM_EVENTS
unset DURABLE_SIM_WRITE_SELF_CHECK DURABLE_SIM_CASE DURABLE_SIM_MINIMIZED DURABLE_CLOCK_SYNC_NATS_URL
git rev-parse --verify HEAD
# Cargo accepts a filter that matches nothing. Reject empty test binaries
# even when another target in the same invocation passed.
run_tests() {
    cargo test --locked --color never "$@" | awk '
        { print; fflush() }
        /^test result: ok\./ { reports++; if ($4 == 0) empty++ }
        END {
            if (!reports || empty) {
                print "UNEXECUTED: missing or empty Rust test suite" > "/dev/stderr"
                exit 1
            }
        }
    '
}

case "${1:-}" in
    offline|conformance)
        flags=(--no-fail-fast)
        if [[ "$1" == offline ]]; then flags+=(--offline); fi
        run_tests "${flags[@]}" \
            --test pipeline_fault_test --test task_state_machine_test \
            --test object_state_machine_test \
            --test handler_contract_test --test wire_format_test \
            --test conformance_fixtures_test --test wire_vectors_test \
            --test wire_transport_vectors_test --test simulation_test \
            --test tlc_history_test --test lifecycle_model_test --test origin_read_freshness_test \
            --test terminal_outcome_race_test --test fault_intersection_test \
            -- --nocapture --test-threads=1
        run_tests "${flags[@]}" --test simulation_test -- \
            --ignored --exact replay_known_defect_cases --nocapture
        ;;
    broker)
        docker info >/dev/null || { echo 'UNEXECUTED: broker checks require Docker' >&2; exit 1; }
        run_tests --test simulation_test drift_ -- --ignored --test-threads=1 --nocapture
        run_tests --test clock_sync_test --test connect_write_nats_read --test origin_authority_test \
            --test object_connect_live_test --test distributed_tracing_test \
            --test shared_partition_live_test --test stream_bootstrap_test \
            --test replicated_conflict_live_test \
            --test timer_origin_live_test --test pending_live_test \
            --test terminal_outcome_race_test --test fault_intersection_test \
            -- --ignored --test-threads=1
        ;;
    *)
        echo 'Usage: check-correctness.sh offline|conformance|broker' >&2
        exit 2
        ;;
esac
