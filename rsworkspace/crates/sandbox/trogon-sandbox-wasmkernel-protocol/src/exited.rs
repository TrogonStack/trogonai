use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::OutputTruncation;

use crate::{Exit, RequestId};

/// The last message of a run. Every output message of that run comes before it.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exited {
    pub id: RequestId,
    pub exit: Exit,
    /// Stdout went past its limit and the rest was dropped.
    pub stdout_truncated: OutputTruncation,
    /// Stderr went past its limit and the rest was dropped.
    pub stderr_truncated: OutputTruncation,
}
