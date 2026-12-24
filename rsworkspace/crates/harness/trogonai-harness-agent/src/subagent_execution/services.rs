//! The service seam a subagent turn runs through.

use async_trait::async_trait;

use trogonai_harness_subagent::AdmissionSnapshot;
use trogonai_harness_subagent::execution::capture::CaptureRequest;
use trogonai_harness_subagent::execution::services::ServiceError;

use crate::subagent_execution::tool_host_runtime::ChildRunner;
use crate::turn_execution::{TurnExecutionError, TurnRun, TurnRunSeams, run_prompt};

/// The service seam a turn runs through: settling who a child answers as, and
/// running the turn itself.
///
/// # Errors
///
/// `capture` returns [`ServiceError`] when the child's live authority could
/// not be resolved; see [`ChildRunner::run`] for `run`'s errors.
#[async_trait(?Send)]
pub trait Services: ChildRunner {
    /// The canonical resolver used to capture and refresh this runtime's admissions.
    fn live_authority(&self) -> Option<&dyn trogonai_harness_subagent::authority::AuthorityResolver> {
        None
    }

    /// Settles the admission a child's next turn runs under.
    async fn capture(&self, request: CaptureRequest) -> Result<AdmissionSnapshot, ServiceError>;
}

/// Why a normal agent turn could not run to completion.
#[derive(Debug, thiserror::Error)]
pub enum NormalAgentError {
    /// The turn was cancelled before it finished.
    #[error("that turn was cancelled")]
    Cancelled,
    /// The agent could not complete that turn, and this is why.
    #[error("the agent could not complete that turn: {0}")]
    AgentExecutionFailed(#[source] Box<TurnExecutionError>),
}

/// Runs one queued prompt through the normal agent's own turn driver.
///
/// This is the seam every normal agent turn runs through in production, in interactive, ask and
/// ACP execution alike; dependency assembly stays outside it, in whatever host is calling.
///
/// # Errors
///
/// [`NormalAgentError::Cancelled`] for a turn that was already cancelled
/// before it could be opened, [`NormalAgentError::AgentExecutionFailed`] for
/// every other way [`run_prompt`] can fail to run one to an ending.
pub async fn run_normal_agent_turn(seams: TurnRunSeams<'_, '_>, turn: TurnRun<'_>) -> Result<(), NormalAgentError> {
    run_prompt(seams, turn).await.map_err(translate)
}

/// What [`run_prompt`] failing means to a caller that only sees
/// [`NormalAgentError`].
fn translate(error: TurnExecutionError) -> NormalAgentError {
    match error {
        TurnExecutionError::Opening(_) => NormalAgentError::Cancelled,
        cause => NormalAgentError::AgentExecutionFailed(Box::new(cause)),
    }
}

#[cfg(test)]
mod tests;
