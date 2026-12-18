"""Validate only the complete named original-Rust factory proof obligations."""
from setup import PIN, ASSET

PREFIX = "processor::execution::wakeup::journal::record::journal_factory_proof::"
EMPTY = "empty_batch_is_rejected"
GUARD = "nonexact_guard_is_rejected"
IDENTITY = "mismatched_event_id_is_rejected"
TYPE = "empty_event_type_is_rejected"
ACCEPT = "one_event_request_is_preserved"
ACCEPT_TWO = "two_event_request_is_preserved"
CLASSIFY_ZERO = "zero_event_requests_are_classified"
CLASSIFY_ONE = "one_event_requests_are_classified"
CLASSIFY_TWO = "two_event_requests_are_classified"
EMPTY_ASSERT = "factory rejects empty batches"
GUARD_ASSERT = "factory rejects nonexact guards"
IDENTITY_ASSERT = "factory rejects mismatched event identities"
TYPE_ASSERT = "factory rejects empty event types"
CLASSIFY_ZERO_ASSERT = "factory classifies zero-event requests"
CLASSIFY_ONE_ASSERT = "factory classifies one-event requests"
CLASSIFY_TWO_ASSERT = "factory classifies two-event requests"
PAYLOAD = "factory preserves payload byte"
ASSERTIONS = {
    EMPTY: {EMPTY_ASSERT},
    GUARD: {GUARD_ASSERT},
    IDENTITY: {IDENTITY_ASSERT},
    TYPE: {TYPE_ASSERT},
    ACCEPT: {
        "factory preserves command identity",
        "factory preserves schedule identity",
        "factory preserves exact guard",
        "factory preserves event count",
        "factory preserves event identity",
        "factory preserves event type",
        "factory preserves payload length",
        PAYLOAD,
        "factory preserves empty headers",
    },
    CLASSIFY_ZERO: {CLASSIFY_ZERO_ASSERT},
    CLASSIFY_ONE: {CLASSIFY_ONE_ASSERT},
    CLASSIFY_TWO: {CLASSIFY_TWO_ASSERT},
}
ASSERTIONS[ACCEPT_TWO] = set(ASSERTIONS[ACCEPT])
COVERS = {
    EMPTY: {"empty batch reaches actual factory"},
    GUARD: {"Any guard reaches actual factory", "StreamExists guard reaches actual factory"},
    IDENTITY: {"first event mismatch reaches actual factory", "second event mismatch reaches actual factory"},
    TYPE: {"first empty type reaches actual factory", "second empty type reaches actual factory"},
    ACCEPT: {"one event reaches actual factory"},
    ACCEPT_TWO: {"two events reach actual factory"},
    CLASSIFY_ZERO: {"empty batch and nonexact guard occur together", "empty batch and exact guard occur together"},
    CLASSIFY_ONE: {"classified valid one-event request reaches acceptance", "nonexact guard and bad one-event input occur together"},
    CLASSIFY_TWO: {"classified valid two-event request reaches acceptance", "nonexact guard and bad two-event input occur together"},
}
ASSERTIONS = {name: {'"' + description + '"' for description in descriptions}
              for name, descriptions in ASSERTIONS.items()}
EMPTY_ASSERT, GUARD_ASSERT, IDENTITY_ASSERT, TYPE_ASSERT, CLASSIFY_ZERO_ASSERT, CLASSIFY_ONE_ASSERT, CLASSIFY_TWO_ASSERT, PAYLOAD = (
    '"' + value + '"' for value in (EMPTY_ASSERT, GUARD_ASSERT, IDENTITY_ASSERT, TYPE_ASSERT,
                                    CLASSIFY_ZERO_ASSERT, CLASSIFY_ONE_ASSERT, CLASSIFY_TWO_ASSERT, PAYLOAD))
FAILURES = {
    "baseline": set(),
    "factory-empty": {(EMPTY, EMPTY_ASSERT), (CLASSIFY_ZERO, CLASSIFY_ZERO_ASSERT)},
    "factory-guard": {(GUARD, GUARD_ASSERT), (CLASSIFY_ONE, CLASSIFY_ONE_ASSERT), (CLASSIFY_TWO, CLASSIFY_TWO_ASSERT)},
    "factory-identity": {(IDENTITY, IDENTITY_ASSERT), (CLASSIFY_ONE, CLASSIFY_ONE_ASSERT), (CLASSIFY_TWO, CLASSIFY_TWO_ASSERT)},
    "factory-type": {(TYPE, TYPE_ASSERT), (CLASSIFY_ONE, CLASSIFY_ONE_ASSERT), (CLASSIFY_TWO, CLASSIFY_TWO_ASSERT)},
    "factory-xor": {(CLASSIFY_ZERO, CLASSIFY_ZERO_ASSERT)},
    "factory-payload": {(ACCEPT, PAYLOAD), (ACCEPT_TWO, PAYLOAD)},
}



def require(condition, message):
    if not condition:
        raise ValueError(message)


def validate(data, exit_code, control="baseline"):
    expected_failures = FAILURES[control]
    selected = set(ASSERTIONS) if control == "baseline" else {name for name, _ in expected_failures}
    require(exit_code == (1 if expected_failures else 0), "Unexpected verifier exit code")
    require(data["metadata"]["kani_version"] == PIN["kani"], "Unexpected Kani version")
    require(ASSET and data["metadata"]["target"] == ASSET["target"], "Unexpected verification target")
    require(data["tools"]["rustc"] == PIN["rustc"], "Unexpected compiler")
    require(data["tools"]["cbmc"].split()[0] == PIN["cbmc"], "Unexpected CBMC")
    metadata = data["harness_metadata"]
    require(len(metadata) == len(selected) and {h["pretty_name"] for h in metadata} == {PREFIX + n for n in selected},
            "Unexpected harness metadata")
    require(all(h["attributes"]["kind"] == "Proof" and h["attributes"]["should_panic"] is False
                and h["is_automatically_generated"] is False for h in metadata), "Unexpected proof attributes")
    verification = data["verification_results"]
    harnesses = verification["results"]
    require(len(harnesses) == len(selected) and {h["harness_id"] for h in harnesses} == {PREFIX + n for n in selected},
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
    require(summary["status"] == "completed" and summary["total_harnesses"] == len(selected) and summary["executed"] == len(selected)
            and summary["failed"] == failed and summary["successful"] == len(selected) - failed,
            "Incomplete or contradictory verification summary")
    return {"harnesses": sorted(selected), "target_assertions": sum(len(ASSERTIONS[n]) for n in selected),
            "satisfied_covers": sum(len(COVERS[n]) for n in selected),
            "checks": totals, "intended_failures": [list(pair) for pair in sorted(observed_failures)]}
