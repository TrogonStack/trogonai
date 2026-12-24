//! Constants for the `ask::tool_world` module.

/// The identity a turn's admission machine is assembled under before any
/// real call arrives. See `trogonai_harness_acp::prompt::tool_world::ADMISSION_CALL_ID`
/// for why this exists at all: only the id is read while assembling; the
/// real call is what the validator is handed at runtime.
pub(crate) const ADMISSION_CALL_ID: &str = "ask_turn_admission";

/// The error a run's result names when a call needed an approval nobody could
/// give, and which [`crate::ask::run::AskExit::for_error_name`] reads as a
/// plain failure.
pub(crate) const NON_INTERACTIVE_PERMISSION_REQUIRED: &str = "NonInteractivePermissionRequired";
