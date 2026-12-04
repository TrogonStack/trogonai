use std::fmt::Display;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "This function writes the established CLI output rather than service telemetry."
    )
)]
pub(super) fn escape_hint() {
    eprintln!("Press Ctrl-] to leave the guest console.");
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "This function writes the established CLI output rather than service telemetry."
    )
)]
pub(super) fn failure(error: &impl Display) {
    eprintln!("console: {error}");
}
