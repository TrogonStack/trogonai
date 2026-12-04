//! How long one command may run once a call is admitted.

use crate::tool_args::InvalidToolArgumentsError;

/// A timeout bound together with when it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveCommandTimeout {
    /// Milliseconds the command may still run.
    pub timeout_ms: usize,
    /// Monotonic instant the bound was established, in milliseconds.
    pub started_ms: i64,
}

/// Combines the call's requested ceiling with an ambient bound already running.
///
/// When no ambient bound exists, the request stands alone and starts now. When one does, the
/// remaining ambient room and the request are both honored by taking the smaller of the two
/// after subtracting elapsed ambient time.
///
/// # Errors
pub fn effective_command_timeout(
    request_timeout_ms: u64,
    ambient_timeout_ms: Option<usize>,
    ambient_started_ms: Option<i64>,
    now_ms: i64,
) -> Result<EffectiveCommandTimeout, InvalidToolArgumentsError> {
    let requested = usize::try_from(request_timeout_ms).map_err(|_| InvalidToolArgumentsError)?;
    let Some(ambient) = ambient_timeout_ms else {
        return Ok(EffectiveCommandTimeout {
            timeout_ms: requested,
            started_ms: now_ms,
        });
    };
    let ambient_started = ambient_started_ms.unwrap_or(now_ms);
    let elapsed = if now_ms <= ambient_started {
        0
    } else {
        usize::try_from(now_ms - ambient_started).unwrap_or(usize::MAX)
    };
    Ok(EffectiveCommandTimeout {
        timeout_ms: ambient.saturating_sub(elapsed).min(requested),
        started_ms: now_ms,
    })
}

#[cfg(test)]
mod tests;
