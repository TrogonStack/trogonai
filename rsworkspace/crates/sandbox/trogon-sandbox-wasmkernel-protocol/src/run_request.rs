use serde::{Deserialize, Serialize};

use crate::{Command, Env, GuestPath, OutputLimit, RequestId, TimeLimit, Who};

/// Runs one command to its end in a fresh shell state. The frame's payload is the command's stdin, which ends after
/// it.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    pub id: RequestId,
    pub command: Command,
    /// Absent, the command starts in the home of `who`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<GuestPath>,
    #[serde(default)]
    pub env: Env,
    pub who: Who,
    pub time_limit_ms: TimeLimit,
    /// Absent, the host's own limit applies. A value above that limit is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<OutputLimit>,
}
