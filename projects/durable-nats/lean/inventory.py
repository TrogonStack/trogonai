"""Reviewed Rust snapshot and theorem groups. Every group is a hand translation."""

REVISION = "956b3882b51c19680e3f7d6ed6cac7ed35d668ed"

SOURCES = {
    "store": "75427fb4bb16590d2e5d6602892c552c246af6c73991cd89102615fcdf25dbf9",
    "promises": "dfaeb68c7225168ee44b7952f3679d951a2bd071c8906fafa89646a4adc4e0d8",
    "tasks": "c97231066f21c12cd192d66e33581de246f7e951ee1bbe3530319af00c082901",
    "handler": "e66acc77ff6df5796fc708a7d59fde3c956847fe15bbfc64171461ca519f6232",
    "protocol": "614d26f15b466658166531fa2b03e1a11418d58f7094b1040469e687816f288f",
    "clock": "05911a62b795b2622e1d498eb143cf789e53cab23571147c9866b781c12b26fc",
    "clock_sync": "a10e5951a6f8e15ba6ec7e0d3c9d8193cda75b1b713afcee7754f575196aedc9",
    "pipeline": "0e9b506d597fb518551c1cc3678366dcbf2508ba0a86ebb1829c6b5aa7bbea79",
    "retention": "45828848a042ede5fcbbdf628d5c1f2378cc7cf51d0c94f3dc4e29305f942575",
}

# Each key also names the assumptions in README.md.
GROUPS = {
    "retention": (
        "Settlement",
        "retained legacy prenumbered",
        "store.is_settled promises.apply_promise_settle promises.settle_promise",
    ),
    "allocation": (
        "Settlement",
        "exhausted monotone numbered increasing",
        "store.next_settlement_seq promises.settle_promise promises.apply_promise_create",
    ),
    "expiry": (
        "Settlement",
        "earlier tieOrder ties",
        "promises.apply_timeouts promises.settle_promise store.next_settlement_seq",
    ),
    "revocation": (
        "Lease",
        "early obsolete wakeFirst",
        (
            "tasks.handle_task_timeout tasks.release_acquisition_to_pending tasks.mark_pending "
            "tasks.handle_task_fulfill"
        ),
    ),
    "ownership": (
        "Lease",
        "takeover staleOwner staleVersion fulfillFirst expiredRoot",
        (
            "tasks.handle_task_acquire tasks.acquire_task tasks.handle_task_timeout "
            "tasks.release_acquisition_to_pending tasks.mark_pending tasks.handle_task_fulfill "
            "handler.decode_task_fulfill protocol.TaskFulfillData"
        ),
    ),
    "id_reuse": (
        "Lease",
        "reusedId",
        (
            "retention.evict_settled_runs promises.apply_promise_create tasks.handle_task_create "
            "tasks.handle_task_acquire tasks.acquire_task tasks.handle_task_fulfill"
        ),
    ),
    "receipt": (
        "Clock",
        "lowerBound safeReading roundingExample overflow",
        "clock_sync.probe clock.now clock.age clock.deadline_now",
    ),
    "availability": (
        "Clock",
        "limits uncertain",
        "clock.record clock.precise clock.uncertainty clock.age clock.failure_at clock.now",
    ),
    "installation": (
        "Clock",
        "suspended authorityLost stable",
        (
            "clock_sync.authority clock_sync.probe clock_sync.probe_into clock.observe_authority "
            "clock.detect_suspend clock.install_probe clock.record_probe"
        ),
    ),
    "retry": (
        "Clock",
        "boundary resample conflictAtDeadline",
        (
            "pipeline.execute_request_with_io_and_limit_on_transport clock.deadline_now "
            "handler.dispatch_with_schedule_limit promises.apply_timeouts"
        ),
    ),
}

REQUIRED_CONTROLS = {
    "retention": "overwrite backfill renumber",
    "allocation": "exhaustion reset reuse skip",
    "expiry": "reverseDeadline reverseId inputOrder",
    "revocation": "earlyWake oldVersion oldDeadline lateWake pendingFulfill",
    "ownership": "revokeWinner reuseVersion staleFulfill expiredRoot",
    "id_reuse": "reuseOffer",
    "receipt": "fractionalTick overflow",
    "availability": "ageLimit stale future rttLimit excess negativeRtt losePrior receiptAge",
    "installation": "suspend authority discardStable",
    "retry": "exclusive cachedTime fallbackTime",
}
