"""Reviewed Rust snapshot and theorem groups. Every group is a hand translation."""

REVISION = "7db1192a4cdeaaad6009f0a8aee9d5aff57de27c"

SOURCES = {
    "store": "7a64ea2ea976a3da942fde456a0c89cef7477de90670f3a664797d6a61d328d0",
    "promises": "e96af3664d4323681262b7833ce5591b9fb3e17e03e2085e936cc30733a4f9a8",
    "tasks": "41dde9ba2e9ce36a91143dba8a5626b75938f510dd22d19e3e2ee235a0320935",
    "handler": "e66acc77ff6df5796fc708a7d59fde3c956847fe15bbfc64171461ca519f6232",
    "protocol": "614d26f15b466658166531fa2b03e1a11418d58f7094b1040469e687816f288f",
    "clock": "05911a62b795b2622e1d498eb143cf789e53cab23571147c9866b781c12b26fc",
    "clock_sync": "a10e5951a6f8e15ba6ec7e0d3c9d8193cda75b1b713afcee7754f575196aedc9",
    "pipeline": "235f740fe7d1623c80abbe20029ae6dfdcefb1d708b3647430ec1cef68fce2d0",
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
    "receipt": "fractionalTick overflow",
    "availability": "ageLimit stale future rttLimit excess negativeRtt losePrior receiptAge",
    "installation": "suspend authority discardStable",
    "retry": "exclusive cachedTime fallbackTime",
}
