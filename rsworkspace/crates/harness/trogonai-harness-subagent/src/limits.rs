//! What the subagent domain will not exceed.
//!
//! Every one of these bounds something a caller controls, which is why they are
//! here rather than spread across the checks that read them: a limit nobody can
//! find is a limit that drifts.

mod constants;

pub use constants::{
    DEFAULT_PAGE_LIMIT, MAX_ADMISSION_ITEM_BYTES, MAX_ADMISSION_ITEMS, MAX_ADMISSION_MCP_BYTES,
    MAX_ADMISSION_MCP_SERVERS, MAX_ADMISSION_MCP_TOOLS, MAX_AGENT_NAME_BYTES, MAX_CANCELLATION_REASON_BYTES,
    MAX_INSPECT_WAIT_MS, MAX_INSTRUCTIONS_BYTES, MAX_MESSAGE_BYTES, MAX_MILESTONES, MAX_MODEL_BYTES, MAX_NAME_BYTES,
    MAX_OPERATION_ID_BYTES, MAX_PAGE_LIMIT, MAX_PROMPT_BYTES, MAX_ROOT_USER_EVIDENCE_BYTES, MAX_STOP_CONDITIONS,
};
