//! Constants for the `ask::tool_world` module.

/// The identity a turn's admission machine is assembled under before any
/// real call arrives. See `trogonai_harness_acp::prompt::tool_world::ADMISSION_CALL_ID`
/// for why this exists at all: only the id is read while assembling; the
/// real call is what the validator is handed at runtime.
pub(crate) const ADMISSION_CALL_ID: &str = "ask_turn_admission";
