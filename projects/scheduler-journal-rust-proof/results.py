"""Fail-closed validation of Kani's exported checks, without source projection."""
from setup import PIN, ASSET

PREFIX = "processor::execution::wakeup::journal::record::journal_constructor_proof::"
ACCEPT = "accepted_fields_are_preserved"
ZERO = "zero_revision_is_rejected"
RECEIPT = "receipt_at_or_before_guard_is_rejected"
OK = "assertion failed: result.is_ok()"
ZERO_ASSERT = "assertion failed: WakeupJournalEntry::new(prepared, 0, receipt()).is_err()"
PAYLOAD = "assertion failed: entry.prepared.events[0].content[0] == payload"
ASSERTIONS = {
    ZERO: {ZERO_ASSERT},
    RECEIPT: {"assertion failed: WakeupJournalEntry::new(prepared, kani::any(), Some(confirmed)).is_err()"},
    ACCEPT: {
        OK,
        "assertion failed: entry.revision == revision",
        "assertion failed: entry.confirmed.map(StreamPosition::as_u64) == confirmed.map(StreamPosition::as_u64)",
        "assertion failed: entry.prepared.command_id.as_uuid().as_u128() == command",
        "assertion failed: entry.prepared.schedule_id.as_uuid().as_u128() == schedule",
        "assertion failed: entry.prepared.events.len() == 1",
        "assertion failed: entry.prepared.events[0].id.as_uuid().as_u128() == event_id",
        'assertion failed: entry.prepared.events[0].r#type.as_bytes() == b"event"',
        "assertion failed: entry.prepared.events[0].content.len() == 1",
        PAYLOAD,
        "assertion failed: entry.prepared.events[0].headers.is_empty()",
        "assertion failed: actual.as_u64() == expected.as_u64()",
        "original guard was not preserved",
    },
}
COVERS = {
    ZERO: {"zero revision input reaches actual constructor"},
    RECEIPT: {"receipt at or before guard reaches actual constructor"},
    ACCEPT: {"accepted scalar preconditions are satisfiable", "actual constructor returns accepted nonempty entry"},
}
FAILURES = {"baseline": set(), "revision": {(ZERO, ZERO_ASSERT), (ACCEPT, OK)},
            "payload": {(ACCEPT, PAYLOAD)}}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def validate(data, exit_code, control="baseline"):
    expected_failures = FAILURES[control]
    require(exit_code == (1 if expected_failures else 0), "Unexpected verifier exit code")
    require(data["metadata"]["kani_version"] == PIN["kani"], "Unexpected Kani version")
    require(ASSET and data["metadata"]["target"] == ASSET["target"], "Unexpected verification target")
    require(data["tools"]["rustc"] == PIN["rustc"], "Unexpected compiler")
    require(data["tools"]["cbmc"].split()[0] == PIN["cbmc"], "Unexpected CBMC")
    metadata = data["harness_metadata"]
    require(len(metadata) == 3 and {h["pretty_name"] for h in metadata} == {PREFIX + n for n in ASSERTIONS},
            "Unexpected harness metadata")
    require(all(h["attributes"]["kind"] == "Proof" and h["attributes"]["should_panic"] is False
                and h["is_automatically_generated"] is False for h in metadata), "Unexpected proof attributes")
    verification = data["verification_results"]
    harnesses = verification["results"]
    require(len(harnesses) == 3 and {h["harness_id"] for h in harnesses} == {PREFIX + n for n in ASSERTIONS},
            "Missing, duplicate or extra harness")
    observed_failures = set()
    totals = {}
    for harness in harnesses:
        name = harness["harness_id"][len(PREFIX):]
        assertions, covers = {}, {}
        checks = harness["checks"]
        require(checks and len({c["id"] for c in checks}) == len(checks), "Missing or duplicate checks")
        for check in checks:
            status, category = check["status"], check["category"]
            description = " ".join(check["description"].split())
            target = check["function"] == PREFIX + name
            if target and category == "assertion":
                require(description not in assertions, "Duplicate target assertion")
                assertions[description] = status
            if category == "cover":
                require(target and description not in covers and status == "Satisfied", "Unsatisfied or unexpected cover")
                covers[description] = status
            elif status == "Failure":
                require(target and category == "assertion" and (name, description) in expected_failures,
                        "Unexpected failure, including safety, unwind or unsupported feature")
                observed_failures.add((name, description))
            else:
                require(status in {"Success", "Unreachable"}, "Unchecked or unknown result status")
        require(set(assertions) == ASSERTIONS[name], "Missing or extra target assertion")
        require(set(covers) == COVERS[name], "Missing or extra cover")
        if control == "baseline":
            require(set(assertions.values()) == {"Success"}, "Target assertion was not checked successfully")
        expected_status = "Failure" if any(n == name for n, _ in expected_failures) else "Success"
        require(harness["status"] == expected_status, "Harness status disagrees with intended checks")
        totals[name] = len(checks)
    require(observed_failures == expected_failures, "Intended source mutation was not detected")
    failed = len({name for name, _ in expected_failures})
    summary = verification["summary"]
    require(summary["status"] == "completed" and summary["total_harnesses"] == 3 and summary["executed"] == 3
            and summary["failed"] == failed and summary["successful"] == 3 - failed,
            "Incomplete or contradictory verification summary")
    return {"harnesses": sorted(ASSERTIONS), "target_assertions": 15, "satisfied_covers": 4,
            "checks": totals, "intended_failures": [list(pair) for pair in sorted(observed_failures)]}
