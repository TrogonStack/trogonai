#[cfg(feature = "session-contracts")]
pub const FILE_DESCRIPTOR_SET_JSON: &[u8] = include_bytes!("session_gen/contracts.json");

#[cfg(feature = "session-contracts")]
pub const PLAN_DESCRIPTOR_SET_JSON: &[u8] = include_bytes!("session_gen/plan-contracts.json");
