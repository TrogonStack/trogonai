/// The identity a turn's admission machine is assembled under before any real
/// call arrives. Only the id is read while assembling; the real call is what
/// the validator is handed at runtime.
pub(crate) const ADMISSION_CALL_ID: &str = "acp_turn_admission";
