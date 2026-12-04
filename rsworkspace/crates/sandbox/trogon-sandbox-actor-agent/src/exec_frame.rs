use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{CommandOutputChunk, RunCommandResponse};

use crate::ExecBegin;

/// One line of the newline-delimited body the exec endpoint returns.
///
/// An attached stream opens with [`ExecFrame::Begin`] and a detached stream opens with a `Started` response.
/// Both carry chunks before the `Completed` response. The legacy endpoint ends detached execution at `Started`;
/// use the detached stream endpoint to keep reading after it.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ExecFrame {
    Chunk(CommandOutputChunk),
    Response(RunCommandResponse),
    Begin(ExecBegin),
}
