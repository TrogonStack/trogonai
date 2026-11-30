//! `check-tool` guest: `run_check` runs a check the person declared, and
//! reuses an earlier pass when nothing it depends on has changed.
//!
//! A check's fingerprint covers its program path and bytes, its arguments, and
//! the content of every declared input. A receipt is reused only for an equal
//! fingerprint, so an edit to an input, a new formatter binary or a changed
//! declaration runs the check again. Only a pass is recorded, and only when
//! the fingerprint and each input's file identity and modification time are the
//! same after the run as before it, so a file edited while the check ran yields
//! no receipt, even one restored before it ended.
//!
//! The check reads the live workspace, not a copy, so one edit is not noticed:
//! one made and restored in place while the check read it, with a modification
//! time equal to the one before the run, because the writer put it back or
//! because the filesystem's clock did not advance.
//!
//! The host starts nothing but the exact declared command.

#![deny(unsafe_code)]

#[allow(
    unsafe_code,
    clippy::result_large_err,
    reason = "wit-bindgen generates the large `CallError` the export contract returns"
)]
mod bindings;

mod constants;
