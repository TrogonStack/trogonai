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



RECORD_SOURCE = "crates/scheduler/trogon-scheduler/src/processor/execution/wakeup/journal/record.rs"
BOUNDS_ASSERT = "index out of bounds: the length is less than or equal to the given index"
PRESERVATION_BOUNDS = {(18, 21), (19, 21), (46, 29), (60, 64)}
PRESERVATION_SPAN = 71


def require(condition, message):
    if not condition:
        raise ValueError(message)


def validate_harness(harness, metadata, control="baseline"):
    """Validate one declared harness, without qualifying a complete factory run."""
    identifier = harness["harness_id"]
    require(identifier.startswith(PREFIX), "Unexpected harness prefix")
    name = identifier[len(PREFIX):]
    require(name in ASSERTIONS and metadata["pretty_name"] == identifier, "Unexpected harness metadata")
    require(metadata["attributes"]["kind"] == "Proof" and metadata["attributes"]["should_panic"] is False
            and metadata["is_automatically_generated"] is False, "Unexpected proof attributes")
    expected_failures = {pair for pair in FAILURES[control] if pair[0] == name}
    expected_bounds = set()
    if name in {ACCEPT, ACCEPT_TWO}:
        source = metadata.get("source")
        require(isinstance(source, dict) and source.get("file") == RECORD_SOURCE,
                "Unexpected compiler bounds source")
        start, end = source.get("start_line"), source.get("end_line")
        require(type(start) is int and type(end) is int and start > 0
                and end - start == PRESERVATION_SPAN, "Unexpected compiler bounds source span")
        expected_bounds = {(str(start + line), str(column)) for line, column in PRESERVATION_BOUNDS}
    assertions, covers, bounds, observed_failures = {}, {}, set(), set()
    checks = harness["checks"]
    require(checks and len({c["id"] for c in checks}) == len(checks), "Missing or duplicate checks")
    for check in checks:
        status, category = check["status"], check["category"]
        description = " ".join(check["description"].split())
        target = check["function"] == identifier
        if target and category == "assertion":
            if description == BOUNDS_ASSERT:
                location = check.get("location")
                require(isinstance(location, dict) and location.get("file") == RECORD_SOURCE,
                        "Unexpected compiler bounds location")
                site = (location.get("line"), location.get("column"))
                require(site in expected_bounds and site not in bounds, "Unexpected or duplicate compiler bounds site")
                require(status == "Success", "Compiler bounds assertion was not checked successfully")
                bounds.add(site)
            else:
                require(description in ASSERTIONS[name], "Unexpected target assertion")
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
    require(bounds == expected_bounds, "Missing compiler bounds assertion")
    require(set(assertions) == ASSERTIONS[name], "Missing or extra target assertion")
    require(set(covers) == COVERS[name], "Missing or extra cover")
    if control == "baseline":
        require(set(assertions.values()) == {"Success"}, "Target assertion was not checked successfully")
    require(observed_failures == expected_failures, "Intended source mutation was not detected")
    require(harness["status"] == ("Failure" if expected_failures else "Success"),
            "Harness status disagrees with intended checks")
    return {"checks": len(checks), "target_assertions": len(assertions), "compiler_bounds": len(bounds),
            "satisfied_covers": len(covers), "intended_failures": [list(pair) for pair in sorted(observed_failures)]}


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
    by_name = {h["pretty_name"]: h for h in metadata}
    verification = data["verification_results"]
    harnesses = verification["results"]
    require(len(harnesses) == len(selected) and {h["harness_id"] for h in harnesses} == {PREFIX + n for n in selected},
            "Missing, duplicate or extra harness")
    observed_failures = set()
    totals, compiler_bounds = {}, {}
    for harness in harnesses:
        identifier = harness["harness_id"]
        result = validate_harness(harness, by_name[identifier], control)
        observed_failures.update(tuple(pair) for pair in result["intended_failures"])
        name = identifier[len(PREFIX):]
        totals[name] = result["checks"]
        compiler_bounds[name] = result["compiler_bounds"]
    require(observed_failures == expected_failures, "Intended source mutation was not detected")
    failed = len({name for name, _ in expected_failures})
    summary = verification["summary"]
    require(summary["status"] == "completed" and summary["total_harnesses"] == len(selected) and summary["executed"] == len(selected)
            and summary["failed"] == failed and summary["successful"] == len(selected) - failed,
            "Incomplete or contradictory verification summary")
    return {"harnesses": sorted(selected), "target_assertions": sum(len(ASSERTIONS[n]) for n in selected),
            "satisfied_covers": sum(len(COVERS[n]) for n in selected),
            "checks": totals, "compiler_bounds": compiler_bounds,
            "intended_failures": [list(pair) for pair in sorted(observed_failures)]}
