"""Compiled Rust perturbations of the generic recovery coroutine."""
from pathlib import Path


RECOVERY_FILE = Path("crates/decider/trogon-decider-runtime/src/stream/recover_append.rs")
INITIAL_CONFIRMATION = """    if let Some(committed) = check(read().await.map_err(AppendRecoveryError::Read)?)? {
        return Ok(committed);
    }
"""
SECOND_READ = """        Err(source) => {
            check(read().await.map_err(AppendRecoveryError::Read)?)?.ok_or(AppendRecoveryError::Unconfirmed(source))
        }
"""
FABRICATED_CONFIRMATION = """        Err(source) => {
            match check(read().await.map_err(AppendRecoveryError::Read)?)? {
                Some(committed) => Ok(committed),
                None => match guard {
                    Some(position) => Ok(AppendStreamResponse { stream_position: position }),
                    None => Err(AppendRecoveryError::Unconfirmed(source)),
                },
            }
        }
"""

CONTROLS = {
    "recoveryReadClosureAppends": (RECOVERY_FILE, "runtime_mir",
        "    let read = || {\n        store.read_stream(ReadStreamRequest {",
        "    let read = || {\n"
        "        let _unpolled = store.append_stream(AppendStreamRequest {\n"
        "            stream_id: original.stream_id,\n"
        "            stream_write_precondition: StreamWritePrecondition::Any,\n"
        "            events: Vec::new(),\n"
        "        });\n"
        "        store.read_stream(ReadStreamRequest {"),
    "recoveryDuplicateIds": (RECOVERY_FILE, "runtime_mir",
        "if ids.is_empty() || ids.len() != original.events.len()", "if ids.is_empty()"),
    "recoveryBypassesInitialConfirmation": (RECOVERY_FILE, "runtime_mir", INITIAL_CONFIRMATION,
        INITIAL_CONFIRMATION.replace("return Ok(committed);", "let _ = committed;")),
    "recoveryChangesResendGuard": (RECOVERY_FILE, "runtime_mir",
        "        stream_write_precondition: original.stream_write_precondition,",
        "        stream_write_precondition: StreamWritePrecondition::Any,"),
    "recoverySkipsSecondRead": (RECOVERY_FILE, "runtime_mir", SECOND_READ,
        "        Err(source) => Err(AppendRecoveryError::Unconfirmed(source)),\n"),
    "recoveryFabricatesConfirmation": (RECOVERY_FILE, "runtime_mir", SECOND_READ, FABRICATED_CONFIRMATION),
}

PROJECTION_REJECTIONS = {
    "recoveryReadClosureAppends": {"recovery read closure contains an unsupported external effect"},
}
REQUIRED_LAW_FAILURES = {
    "recoveryDuplicateIds": {"sourceRecoveryRejectsAmbiguousRequest"},
    "recoveryBypassesInitialConfirmation": {"sourceRecoveryInitialConfirmationStops", "sourceRecoveryAcceptsInitial"},
    "recoveryChangesResendGuard": {"sourceRecoveryTracePreservesRequest"},
    "recoverySkipsSecondRead": {"sourceRecoveryResendErrorRechecks", "sourceRecoveryAcceptsRecheck"},
    "recoveryFabricatesConfirmation": {"sourceRecoverySuccessHasEvidence"},
}
