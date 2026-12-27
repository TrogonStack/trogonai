"""Reviewed Rust snapshot and theorem groups. Every group is a hand translation."""

REVISION = "502c1d372db4a27cdc7115e17a80c2c3619d7a2e"

SOURCES = {
    "store": "7a64ea2ea976a3da942fde456a0c89cef7477de90670f3a664797d6a61d328d0",
    "promises": "0f7f0981fa319bb595669a82b406a28b455f36296ce90952846d7149d596cd9b",
    "tasks": "d5070642044d121fb586e6c8116e10ac49fb46a8c1038a7ad56d634b491fb027",
    "handler": "e66acc77ff6df5796fc708a7d59fde3c956847fe15bbfc64171461ca519f6232",
    "protocol": "91dddc1316db3c8f0bec352e668d207ded5658bd0061de6c5a022bdcce04c241",
    "clock": "05911a62b795b2622e1d498eb143cf789e53cab23571147c9866b781c12b26fc",
    "clock_sync": "a10e5951a6f8e15ba6ec7e0d3c9d8193cda75b1b713afcee7754f575196aedc9",
    "pipeline": "563e42222f36b305830002308c71936460dc3545bc15dccacd9d89446e4510a3",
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
