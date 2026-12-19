use durable_nats_sdk::protection::{
    is_empty_value, Field, Outcome as Settlement, PayloadCodec, ProtectedCodec,
};

use super::{
    codec, ArgsDigest, Capture, CaptureError, DurablePromise, Value, ARGS_TAG, MODULE_TAG,
    RUNTIME_TAG,
};
use crate::{host::JOURNAL_TAG, Outcome};

impl Capture {
    /// Open every application field before executing the pinned guest. Never
    /// expose the clear snapshot or a report containing guest-derived strings.
    pub async fn replay_protected(
        bytes: &[u8],
        original: &[u8],
        codec: &ProtectedCodec,
    ) -> Result<(&'static str, bool), CaptureError> {
        let mut capture = Self::from_wire(bytes)?;
        if capture.origin != codec.origin() {
            return Err(CaptureError::Protected);
        }
        let mut tags = capture.root.tags.clone();
        // Unsigned context specific to this offline format. Validate the
        // runtime and pin through the same checks as a clear capture.
        tags.remove(MODULE_TAG);
        tags.remove(RUNTIME_TAG);
        if tags.remove(JOURNAL_TAG).is_some_and(|tag| tag != "1") {
            return Err(CaptureError::Protected);
        }
        codec
            .validate_tags(&tags)
            .map_err(|_| CaptureError::Protected)?;
        open_record(&mut capture.root, codec)?;
        for record in capture.children.iter_mut().chain(&mut capture.references) {
            codec
                .validate_tags(&record.tags)
                .map_err(|_| CaptureError::Protected)?;
            open_record(record, codec)?;
        }
        capture.validate()?;
        let outcome = capture.replay(original, None).await.original.outcome;
        let label = match outcome {
            Outcome::Match => "match",
            Outcome::ReproducedFailure => "reproduced_failure",
            Outcome::Frontier { .. } => "frontier",
            Outcome::Diverged { .. } => "diverged",
            Outcome::NewEffect { .. } => "new_effect",
            Outcome::ResultMismatch => "result_mismatch",
            Outcome::DigestMismatch => "digest_mismatch",
            Outcome::LimitsExceeded => "limits_exceeded",
            Outcome::InsufficientHistory => "insufficient_history",
            Outcome::Corrupt => "corrupt",
            Outcome::DebuggerError => "debugger_error",
        };
        Ok((label, outcome.reproduced()))
    }
}

fn open_record(
    record: &mut DurablePromise,
    protection: &ProtectedCodec,
) -> Result<(), CaptureError> {
    use CaptureError::Protected;
    let logical = protection
        .decode_wire(&record.param, &record.id, Field::Param, None, None)
        .map_err(|_| Protected)?;
    if let Some(tag) = record.tags.get_mut(ARGS_TAG) {
        if !protection
            .verify_fingerprint(tag, &logical)
            .map_err(|_| Protected)?
        {
            return Err(Protected);
        }
        // Only the private clear replay adapter uses an unkeyed digest.
        let args: Vec<Value> = serde_json::from_value(logical.clone()).map_err(|_| Protected)?;
        *tag = ArgsDigest::of(&args).map_err(|_| Protected)?.to_string();
    }
    record.param = codec::encode(&logical).map_err(|_| Protected)?;
    record.value = match record.state.as_str() {
        "pending" if is_empty_value(&record.value) => return Ok(()),
        "resolved" => {
            let result = protection
                .decode_wire(
                    &record.value,
                    &record.id,
                    Field::Value,
                    Some(Settlement::Resolved),
                    None,
                )
                .map_err(|_| Protected)?;
            codec::encode(&result).map_err(|_| Protected)?
        }
        "rejected" => Value {
            data: Some(
                PayloadCodec::Protected(protection.clone())
                    .decode_rejection_message(&record.value, &record.id)
                    .map_err(|_| Protected)?,
            ),
            headers: None,
        },
        _ => return Err(Protected),
    };
    Ok(())
}
