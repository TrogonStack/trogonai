"""Reviewed Rust snapshot and theorem groups. Every group is a hand translation."""

REVISION = "ca1a0c962fdcdce9f31713ed65dad0b2c4e26f0b"

SOURCES = {
    "store": "ff57e9ad639670f8464cfcc4363ee601d6ed56161a729834010a34c755976a86",
    "promises": "b69a103a3a078e4a89ec5955ceaeca5d9ea206e21fe009ed849236f1b23af96a",
    "tasks": "d64de0334c99acdf95630dd2f8e5ad25e5bc0c8a1e54a4326cfdf3305f8f6331",
    "handler": "0fecea2ef6bd9004a2c2bd54e99e5d4ad00e789c6bd8c10ca7236fd54113954e",
    "protocol": "bead85a3e04c8195a64244328ff25e2476b768cc08a9cc19611387b9cf22fb3b",
    "clock": "05911a62b795b2622e1d498eb143cf789e53cab23571147c9866b781c12b26fc",
    "clock_sync": "a10e5951a6f8e15ba6ec7e0d3c9d8193cda75b1b713afcee7754f575196aedc9",
    "pipeline": "b98795c1d0a409e5fb64376893d16520c8c0f4e0f789608178eefd94ed9dcec2",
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
        "tasks.handle_task_timeout tasks.release_acquisition_to_pending tasks.handle_task_fulfill",
    ),
    "ownership": (
        "Lease",
        "takeover staleOwner staleVersion fulfillFirst expiredRoot",
        (
            "tasks.handle_task_acquire tasks.handle_task_timeout tasks.handle_task_fulfill "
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
