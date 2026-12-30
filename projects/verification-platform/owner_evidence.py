"""Offline validators for mixed owner suites and source-proof freshness checks."""

import json
import re
from hashlib import sha256

from catalog import ROOT, unique_fields

STORE = "decider-store"
JOURNAL = "scheduler-journal"
SOURCES = {
    "scheduler-proof": "projects/scheduler-proof",
    "journal-source-proof": "projects/scheduler-journal-proof",
}
EXPORT = "TROGONAI_DECIDER_STORE_EXPORT"
ARTIFACTS = {
    "jetstream.json",
    "omitted.json",
    "DeciderStore.tla",
    "Guarded.cfg",
    "laws",
    "stores",
    "conformance",
    "control",
    "everystate.version",
    "lean.version",
    "rust.version",
}
MODELS = {
    STORE: {"decider-store": "DeciderStore", "decider-recovery": "AppendRecovery"},
    JOURNAL: {"decider-journal": "JournalRecovery"},
}
CONFIGS = {
    "decider-store": {
        "Guarded": "pass",
        "Partial": "WholeBatch",
        "Unchecked": "OneWinner",
        "SnapshotOnly": "CompleteRead",
        "TimeoutAsConflict": "HonestReplies",
        "LostCommit": "NoLostCommit",
        "LostRequest": "NoLostRequest",
    },
    "decider-recovery": {
        "Guarded": "pass",
        "RefreshGuard": "AtMostOnce",
        "MatchFirst": "ConfirmedExact",
        "RejectTimeout": "SupersededOnlyByOther",
        "WitnessRecheck": "NoRecoveredResend",
    },
    "decider-journal": {
        "Guarded": "pass",
        "Fair": "pass",
        "BeforePrepare": "JournalBeforeSend",
        "LocalCandidate": "JournalBeforeSend",
        "ReplacePrepared": "ImmutablePreparation",
        "RefreshGuard": "AtMostOnce",
        "ForgetOnCrash": "ImmutablePreparation",
        "ForgedConfirmation": "ConfirmedExact",
        "WitnessCrash": "NoRecoveredCrash",
        "WitnessPreparedCrash": "NoRecoveredPreparedCrash",
        "WitnessInFlightCrash": "NoRecoveredInFlightCrash",
        "WitnessCommittedCrash": "NoRecoveredCommittedCrash",
        "WitnessConfirmedCrash": "NoRecoveredConfirmedCrash",
        "WitnessPrepareReply": "NoRecoveredPrepareReply",
        "WitnessSettleReply": "NoRecoveredSettleReply",
    },
}
LAWS = {
    STORE: (
        "DeciderStore",
        [
            "snapshotReplay",
            "currentAppendsWholeBatch",
            "staleWritesNothing",
            "secondWriterConflicts",
            "replayAfterContention",
            "timeoutIsAmbiguous",
            "noMoreCommits",
            "immutableGuardAtMostOnce",
            "exactBatchAfterLaterAppends",
        ],
    ),
    JOURNAL: (
        "DeciderJournal",
        [
            "firstPreparationWins",
            "preparedRequestCannotChange",
            "unpreparedCannotSend",
            "sendUsesCanonicalRequest",
            "confirmationPreservesRequest",
            "operationPreservesOriginal",
            "restartResumesOriginal",
            "restartPreservesGuard",
            "settlementRequiresExactHistory",
            "settledReceiptNeverChanges",
            "acknowledgementRequiresRetainedEvidence",
            "acknowledgementRejectsMissingBatch",
            "crashKeepsDurableReceipt",
            "consumedGuardRejectsAllDeliveries",
            "durableOriginalAtMostOnce",
        ],
    ),
}
NATIVE = {
    STORE: [
        "store_contract::tests::retained_store_contract",
        "suffix_checker_rejects_a_current_position_paired_with_missing_events",
        "command_execution_tests::retained_store_contract",
        "store_contract_preserves_commit_timeout_as_an_unknown_outcome",
        "recovery_recognizes_the_whole_original_batch_before_later_writes",
        "recovery_resends_once_only_with_the_unchanged_guard",
        "recovery_refuses_partial_reordered_changed_or_reused_events",
        "recovery_never_guesses_a_missing_guard_or_identity",
        "recovery_rechecks_a_failed_resend_without_looping",
        "store_contract_recovers_lost_ack_after_expiry_and_restart",
        "store_contract_recovers_loss_before_send_and_fences_late_original",
    ],
    JOURNAL: [
        "journal_prepared_request_preserves_the_original_guard_and_envelope",
        "journal_serialization_preserves_pending_and_confirmed_requests",
        "journal_decode_rejects_malformed_or_misidentified_records",
        "journal_configuration_rejects_eviction_expiry_and_alternate_sources",
        "journal_wakeup_persists_original_before_reporting_committed",
        "journal_confirmed_receipt_never_creates_missing_evidence",
        "journal_failed_prepare_never_appends",
        "journal_failed_settlement_never_reports_success",
        "journal_load_failure_never_redecides_or_reads_the_clock",
        "journal_confirmed_original_is_found_before_later_writes_without_a_clock",
        "journal_application_restart_covers_send_and_settlement_boundaries",
        "journal_real_compare_and_set_keeps_the_first_request_and_receipt",
        "journal_tombstone_is_never_recreated_as_an_absent_request",
        "journal_existing_expiring_bucket_is_refused_without_mutation",
        "journal_backend_read_failure_is_not_an_absent_request",
        "journal_concurrent_wakeup_processors_share_the_canonical_request",
        "journal_superseded_original_requires_review_without_redeciding",
    ],
}


def configs(name):
    return {
        f"tlaworkspace/{folder}/{cfg}.cfg": "pass"
        if result == "pass"
        else f"violation {result}"
        for folder in MODELS[name]
        for cfg, result in CONFIGS[folder].items()
    }


def inputs(name, row):
    paths = {
        row["entrypoint"],
        *row["sources"],
        "rsworkspace/Cargo.lock",
        "rsworkspace/Cargo.toml",
        "rsworkspace/rust-toolchain.toml",
        ".config/mise/config.toml",
    }
    if name in SOURCES:
        paths.update(
            str(p.relative_to(ROOT)) for p in (ROOT / SOURCES[name]).glob("*.py")
        )
        paths.add("projects/scheduler-proof/toolchain.json")
    else:
        paths.update(configs(name))
        paths.add(".config/mise/tasks/tla/check")
        paths.update(
            f"tlaworkspace/{folder}/{model}.tla"
            for folder, model in MODELS[name].items()
        )
        crates = ["decider/trogon-decider-runtime", "decider/trogon-decider-nats"]
        if name == JOURNAL:
            crates.append("scheduler/trogon-scheduler")
        for crate in crates:
            root = ROOT / "rsworkspace/crates" / crate
            paths.add(str((root / "Cargo.toml").relative_to(ROOT)))
            paths.update(str(p.relative_to(ROOT)) for p in (root / "src").rglob("*.rs"))
    return tuple(sorted(paths))


def decoded(data):
    return json.loads(data, object_pairs_hook=unique_fields)


def diagnostic(message, status):
    if status == 0:
        valid = b"Trace conforms: 3 observations matched;" in message
    else:
        valid = (
            b"Trace does not conform to DeciderStore:" in message
            and b"(observation 3 of 3) cannot be matched" in message
        )
    if not valid:
        raise ValueError("unexpected trace diagnostics")


def verify_export(files):
    if files.keys() != ARTIFACTS | {"manifest.json"}:
        raise ValueError("unexpected trace export inventory")
    manifest = decoded(files["manifest.json"])
    expected = {
        "schema": 1,
        "conform_exit": 0,
        "control_exit": 20,
        "sha256": {f: sha256(files[f]).hexdigest() for f in ARTIFACTS},
    }
    if json.dumps(manifest, sort_keys=True) != json.dumps(expected, sort_keys=True):
        raise ValueError("incomplete or altered trace export")
    for name in ("Guarded.cfg", "DeciderStore.tla"):
        if files[name] != (ROOT / "tlaworkspace/decider-store" / name).read_bytes():
            raise ValueError("conformance model differs from this checkout")
    trace = decoded(files["jetstream.json"])
    omitted = decoded(files["omitted.json"])
    for winner, batch in enumerate(([1, 2], [3, 4])):
        replies = ["conflict", "conflict"]
        replies[winner] = "committed"
        expected = [
            {"state": {"history": [0]}},
            {"state": {"history": [0, *batch], "reply": replies}},
            {
                "state": {
                    "reply": replies,
                    "readDone": True,
                    "observed": 3,
                    "suffix": batch,
                }
            },
        ]
        if json.dumps(trace, sort_keys=True) == json.dumps(expected, sort_keys=True):
            break
    else:
        raise ValueError("invalid JetStream race or incomplete suffix")
    expected[-1]["state"]["suffix"] = []
    if json.dumps(omitted, sort_keys=True) != json.dumps(expected, sort_keys=True):
        raise ValueError("control must omit only the replay suffix")
    diagnostic(files["conformance"], 0)
    diagnostic(files["control"], 20)
    tools = {
        t: files[t + ".version"].decode().strip()
        for t in ("everystate", "lean", "rust")
    }
    if (
        tools["everystate"] != "everystate 0.4.2"
        or "4.35.0-rc4" not in tools["lean"]
        or not re.fullmatch(r"rustc [^\n]+\ncargo [^\n]+", tools["rust"])
    ):
        raise ValueError("missing or unexpected conformance tool version")
    return {
        "winner": winner + 1,
        "suffix": batch,
        "conform_exit": 0,
        "control_exit": 20,
        "tools": tools,
    }


def proofs(name, text):
    group, laws = LAWS[name]
    observed = re.findall(
        rf"^'{group}\.(\w+)' does not depend on any axioms$", text, re.MULTILINE
    )
    if sorted(observed) != sorted(laws) or re.search(
        rf"^'{group}\..* depends on axioms:", text, re.MULTILINE
    ):
        raise ValueError("unexpected Lean theorem or axiom inventory")
    return sorted(observed)


def native(name, text):
    actual = re.findall(
        r"^test ([\w:]+)( - should panic)? \.\.\. ok$", text, re.MULTILINE
    )
    totals = re.findall(
        r"^test result: ok\. (\d+) passed; 0 failed; 0 ignored; 0 measured; \d+ filtered out;.*$",
        text,
        re.MULTILINE,
    )
    if len(totals) != (2 if name == STORE else 1) or sum(map(int, totals)) != len(
        actual
    ):
        raise ValueError("missing or incomplete Rust summary")
    for required in NATIVE[name]:
        panic = " - should panic" if required.startswith("suffix_checker_") else ""
        if (
            sum(
                1
                for test, mark in actual
                if (test == required or test.endswith("::" + required))
                and mark == panic
            )
            != 1
        ):
            raise ValueError(f"missing or duplicate Rust case {required}")
    return sorted(test for test, _ in actual)


def mixed(name, text, files):
    laws = proofs(name, text)
    tests = native(name, text)
    expected = configs(name)
    results = re.findall(
        r"^ok +(\S+\.cfg): (.+?) \(([0-9,]+) distinct states found\)$",
        text,
        re.MULTILINE,
    )
    if (
        len(results) != len(expected)
        or {cfg: result for cfg, result, _ in results} != expected
        or re.search(r"^FAIL ", text, re.MULTILINE)
    ):
        raise ValueError("missing or unexpected TLC configuration or outcome")
    counts = {cfg: int(count.replace(",", "")) for cfg, _, count in results}
    if min(counts.values()) < 1:
        raise ValueError("TLC search was empty")
    result = {
        "lean_model": laws,
        "rust_tests": tests,
        "tlc_model": expected,
        "counts": counts,
        "inventory": [
            *laws,
            *tests,
            *(cfg for cfg, res in expected.items() if res == "pass"),
        ],
        "controls": [cfg for cfg, res in expected.items() if res != "pass"],
    }
    if name == STORE:
        result["trace_conformance"] = verify_export(files)
        if (
            proofs(name, files["laws"].decode()) != laws
            or native(name, files["stores"].decode()) != tests
        ):
            raise ValueError("export and owner inventories disagree")
        result["controls"].append("omitted-suffix")
    return result


SCHEDULER_CONTROLS = {"reviveDeleted", "admitDeleted", "acceptDeleted", "rejectAll", "wrongField"}
JOURNAL_CONTROLS = {
    "headerInsertTwice",
    "eventCloneDropsPayload",
    "writableConfirmedRoute",
    "bypassedPreparedReceipt",
    "droppedPayload",
    "serializedMapperDropsPayload",
    "skippedPayload",
    "manualSerializeDropsContent",
    "manualDeserializeRejectsValid",
    "alwaysReject",
    "zeroRevision",
    "terminalAtGuard",
    "idOnlyEnvelope",
    "recoveryReadClosureAppends",
    "recoveryDuplicateIds",
    "recoveryBypassesInitialConfirmation",
    "recoveryChangesResendGuard",
    "recoverySkipsSecondRead",
    "recoveryFabricatesConfirmation",
}


def source_receipt(name):
    return ROOT / SOURCES[name] / ".evidence/result.json"


def freshness(name, text, data):
    report = decoded(data)
    journal = name == "journal-source-proof"
    marker = (
        "Journal proof evidence matches current source, dependency, tool and projector inputs"
        if journal
        else "Evidence matches current inputs in "
    )
    if sum(line.startswith(marker) for line in text.splitlines()) != 1:
        raise ValueError("missing owner freshness check")
    if (report["schema"], report["scope"]) != (
        (1, "scheduler.journal.source")
        if journal
        else (2, "scheduler.resume.marshalling")
    ):
        raise ValueError("wrong source proof")
    modules = ["Properties.lean"]
    if journal:
        modules.append("RecoveryProperties.lean")
    expected = set()
    for module in modules:
        path = SOURCES[name] + "/" + module
        content = (ROOT / path).read_bytes()
        if sha256(content).hexdigest() != report["inputs"]["files_sha256"][path]:
            raise ValueError("changed property source")
        expected.update(re.findall(r"^theorem (\w+)", content.decode(), re.MULTILINE))
    allowed = {"propext", "Classical.choice", "Quot.sound"} if journal else set()
    laws = report["theorems"]
    if (
        not expected
        or expected != set(laws)
        or any(not isinstance(ax, list) or set(ax) - allowed for ax in laws.values())
    ):
        raise ValueError("unexpected theorem inventory or axiom")
    controls = report[
        "rejected_rust_source_mutations" if journal else "rejected_variants"
    ]
    required = JOURNAL_CONTROLS if journal else SCHEDULER_CONTROLS
    if set(controls) != required or not all(controls.values()):
        raise ValueError("missing mutation witness")
    generated = report["generated_sha256"]
    if journal:
        checker = report["rejected_lean_checker_controls"]
        if set(checker) != {"falseTheorem", "domainAxiom", "sorry"} or not all(
            checker.values()
        ):
            raise ValueError("missing checker controls")
        for control, info in controls.items():
            if (
                info["stage"] not in {"projection", "kernel"}
                or info["mutated_compiler_sha256"]
                != generated[control + "/mutant.llbc"]
                or (info["stage"] == "kernel" and not info["failed_theorems"])
            ):
                raise ValueError("invalid source mutation outcome")
        required_files = {
            "record.llbc",
            "inspect.llbc",
            "Source.lean",
            "Inspect.lean",
            "Caller.lean",
            "Recovery.lean",
            "scheduler.mir",
            "runtime.mir",
            "axioms.jsonl",
        }
    else:
        required_files = {"Replay.lean", "domain.llbc", "wire.llbc", "lean.jsonl"}
    tools = report["inputs"]["tools_sha256"]
    if (
        not required_files <= generated.keys()
        or not {"lean", "charon", "charon-driver"} <= tools.keys()
        or not all(
            re.fullmatch("[a-f0-9]{64}", h)
            for h in [*generated.values(), *tools.values()]
        )
        or not report["assumptions"]
    ):
        raise ValueError("missing generated artifacts, tools or assumptions")
    return {
        "mode": "owner-freshness-only",
        "scope": report["scope"],
        "inventory": sorted(laws),
        "controls": sorted(controls),
        "checker_controls": sorted(checker) if journal else [],
        "assumptions": report["assumptions"],
        "tools": tools,
        "generated": generated,
    }
