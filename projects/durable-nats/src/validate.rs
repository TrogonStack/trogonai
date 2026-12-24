use validator::ValidationError;

/// Maximum allowed length for `workflow:origin` on the NATS request path.
pub const ORIGIN_MAX_LEN: usize = 4096;

/// Server-envelope checks applied before `dispatch` on the NATS path:
/// non-empty origin, non-empty corrId/version, no null bytes in origin,
/// origin length ≤ [`ORIGIN_MAX_LEN`].
#[allow(clippy::result_unit_err)] // public signature; the only failure is "reject", callers need no detail
pub fn validate_nats_request_head(origin: &str, corr_id: &str, version: &str) -> Result<(), ()> {
    if origin.is_empty() {
        return Err(());
    }
    if corr_id.is_empty() || version.is_empty() {
        return Err(());
    }
    if origin.contains('\x00') || origin.len() > ORIGIN_MAX_LEN {
        return Err(());
    }
    Ok(())
}

/// Custom validator: the archive reference is written only by the engine.
pub fn no_archive_reference(tags: &crate::protocol::Tags) -> Result<(), ValidationError> {
    if tags.contains_key(crate::constants::TAG_ARCHIVE) {
        return Err(ValidationError::new("no_archive_reference"));
    }
    Ok(())
}

/// Custom validator: rejects strings containing null bytes.
pub fn no_null_bytes_str(value: &str) -> Result<(), ValidationError> {
    if value.contains('\x00') {
        return Err(ValidationError::new("no_null_bytes"));
    }
    Ok(())
}

fn max_utf8_bytes(value: &str, max: u64, code: &'static str) -> Result<(), ValidationError> {
    if value.len() as u64 > max {
        return Err(ValidationError::new(code));
    }
    Ok(())
}

/// Cancellation-owned bounds are UTF-8 byte lengths, not character counts.
pub fn cancel_id_max_bytes(value: &str) -> Result<(), ValidationError> {
    max_utf8_bytes(
        value,
        crate::protocol::CANCEL_ID_MAX_LEN,
        "cancel_id_max_bytes",
    )
}

pub fn cancel_reason_code_max_bytes(value: &str) -> Result<(), ValidationError> {
    max_utf8_bytes(
        value,
        crate::protocol::CANCEL_REASON_CODE_MAX_LEN,
        "cancel_reason_code_max_bytes",
    )
}

pub fn cancel_reason_detail_max_bytes(value: &str) -> Result<(), ValidationError> {
    max_utf8_bytes(
        value,
        crate::protocol::CANCEL_REASON_DETAIL_MAX_LEN,
        "cancel_reason_detail_max_bytes",
    )
}

pub fn cancel_requester_max_bytes(value: &str) -> Result<(), ValidationError> {
    max_utf8_bytes(
        value,
        crate::protocol::CANCEL_REQUESTER_MAX_LEN,
        "cancel_requester_max_bytes",
    )
}

pub fn cancel_evidence_max_bytes(value: &str) -> Result<(), ValidationError> {
    max_utf8_bytes(
        value,
        crate::protocol::CANCEL_EVIDENCE_MAX_LEN,
        "cancel_evidence_max_bytes",
    )
}

/// Compensation-owned bounds are UTF-8 byte lengths, not character counts.
pub fn compensation_action_id_max_bytes(value: &str) -> Result<(), ValidationError> {
    max_utf8_bytes(
        value,
        crate::protocol::COMPENSATION_ACTION_ID_MAX_LEN,
        "compensation_action_id_max_bytes",
    )
}

pub fn compensation_child_id_max_bytes(value: &str) -> Result<(), ValidationError> {
    max_utf8_bytes(
        value,
        crate::protocol::COMPENSATION_TARGET_CHILD_ID_MAX_LEN,
        "compensation_child_id_max_bytes",
    )
}

pub fn compensation_target_child_id_max_bytes(value: &str) -> Result<(), ValidationError> {
    max_utf8_bytes(
        value,
        crate::protocol::COMPENSATION_TARGET_CHILD_ID_MAX_LEN,
        "compensation_target_child_id_max_bytes",
    )
}

pub fn compensation_group_max_bytes(value: &str) -> Result<(), ValidationError> {
    max_utf8_bytes(
        value,
        crate::protocol::COMPENSATION_GROUP_MAX_LEN,
        "compensation_group_max_bytes",
    )
}

pub fn compensation_wait_id_max_bytes(value: &str) -> Result<(), ValidationError> {
    max_utf8_bytes(
        value,
        crate::protocol::COMPENSATION_WAIT_ID_MAX_LEN,
        "compensation_wait_id_max_bytes",
    )
}

pub fn compensation_reason_max_bytes(value: &str) -> Result<(), ValidationError> {
    max_utf8_bytes(
        value,
        crate::protocol::COMPENSATION_REASON_MAX_LEN,
        "compensation_reason_max_bytes",
    )
}

pub fn compensation_resolution_max_bytes(value: &str) -> Result<(), ValidationError> {
    max_utf8_bytes(
        value,
        crate::protocol::COMPENSATION_RESOLUTION_MAX_LEN,
        "compensation_resolution_max_bytes",
    )
}

fn compensation_allowed_resolutions_inner(
    values: &[String],
    allow_empty: bool,
) -> Result<(), ValidationError> {
    if !allow_empty && values.is_empty() {
        return Err(ValidationError::new(
            "compensation_allowed_resolutions_empty",
        ));
    }
    if values.len() > crate::protocol::COMPENSATION_MAX_ALLOWED_RESOLUTIONS {
        return Err(ValidationError::new("compensation_allowed_resolutions_max"));
    }
    for value in values {
        if value.is_empty() || value.contains('\0') {
            return Err(ValidationError::new(
                "compensation_allowed_resolution_invalid",
            ));
        }
        compensation_resolution_max_bytes(value)?;
    }
    Ok(())
}

pub fn compensation_allowed_resolutions(values: &[String]) -> Result<(), ValidationError> {
    compensation_allowed_resolutions_inner(values, false)
}

pub fn compensation_optional_allowed_resolutions(values: &[String]) -> Result<(), ValidationError> {
    compensation_allowed_resolutions_inner(values, true)
}

/// Custom validator: accepts 5-field or 6-field cron expressions.
pub fn validate_cron_fields(value: &str) -> Result<(), ValidationError> {
    crate::cron::parse_cron(value)
        .map(|_| ())
        .map_err(|_| ValidationError::new("cron_fields"))
}

/// Custom validator: accepts only `resolved`, `rejected`, or `rejected_canceled`
/// for `PromiseSettleData.state`.
pub fn promise_settle_state(value: &str) -> Result<(), ValidationError> {
    match value {
        "resolved" | "rejected" | "rejected_canceled" => Ok(()),
        _ => Err(ValidationError::new("promise_settle_state")),
    }
}

/// Custom validator: accepts any of the five promise states for
/// `PromiseSearchData.state`. Unlike `promise_settle_state`, this also
/// accepts `pending` and `rejected_timedout`, states a promise can be
/// searched for but never explicitly settled to via `promise.settle`.
pub fn promise_search_state(value: &str) -> Result<(), ValidationError> {
    match value {
        "pending" | "resolved" | "rejected" | "rejected_canceled" | "rejected_timedout" => Ok(()),
        _ => Err(ValidationError::new("promise_search_state")),
    }
}

/// Custom validator: accepts only `pending`, `acquired`, `suspended`,
/// `halted`, or `fulfilled` for `TaskSearchData.state`.
pub fn task_search_state(value: &str) -> Result<(), ValidationError> {
    match value {
        "pending" | "acquired" | "suspended" | "halted" | "fulfilled" => Ok(()),
        _ => Err(ValidationError::new("task_search_state")),
    }
}
