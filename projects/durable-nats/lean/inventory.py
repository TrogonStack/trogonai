"""Reviewed Rust snapshot and theorem groups. Every group is a hand translation."""

REVISION = "2a419327e3ebd1d76b351bd57918f00669bea013"

SOURCES = {
    "store": "1203b9d6234cfd0ef831d2ef92ef47e5ba06685d3f18f0d1fb18b60e7013cbbb",
    "promises": "12a33de997fc05789b8d4c1b6a519665f3a598c56252e2db1ab2a723dea0d766",
    "tasks": "c1427fab4e5115dd3901a42fc7c1a47254e559fa4ac6db9a68e1db750b3d4009",
    "handler": "e66acc77ff6df5796fc708a7d59fde3c956847fe15bbfc64171461ca519f6232",
    "protocol": "614d26f15b466658166531fa2b03e1a11418d58f7094b1040469e687816f288f",
    "clock": "05911a62b795b2622e1d498eb143cf789e53cab23571147c9866b781c12b26fc",
    "clock_sync": "a10e5951a6f8e15ba6ec7e0d3c9d8193cda75b1b713afcee7754f575196aedc9",
    "pipeline": "58641a5835d09028be290d83f00eaa67168d62b0113fd8eca5f416db32280b3a",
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
