use std::fmt::Debug;

use trogon_std::env::{ReadEnv, SystemEnv};

pub(crate) fn compute_diagnostics_enabled() -> bool {
    SystemEnv.var_os("SANDBOX_COMPUTE_DIAGNOSTICS").is_some()
}

pub(crate) fn compute_request_failure(id: u64, operation: u32, error: &impl Debug) {
    if tracing::event_enabled!(tracing::Level::ERROR, request_id, operation, error, message) {
        tracing::error!(request_id = id, operation, error = ?error, "sandbox compute request failure");
    } else {
        compute_request_failure_stderr(id, operation, error);
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "Operator-selected diagnostics must remain visible in standalone hosts without a tracing subscriber."
    )
)]
fn compute_request_failure_stderr(id: u64, operation: u32, error: &impl Debug) {
    eprintln!("sandbox compute request failure: id={id} operation={operation} error={error:?}");
}

#[cfg(test)]
mod tests;
