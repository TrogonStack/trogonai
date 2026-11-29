//! What one shell call is given and what it answers with.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use trogonai_harness_contracts::{CapturedCommandHost, ToolContext};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_tooling::ResultCommitToken;
use trogonai_harness_tooling::command_admission::CommandExecutionAuthority;
use trogonai_harness_tooling::command_artifact::CommandArtifacts;
use trogonai_harness_tooling::command_replay::ReplaySpoolStore;
use trogonai_harness_tooling::managed_execution::Runtime;

use super::delivery::{FinishError, PublishedMetadata};

/// Everything one shell call needs besides the decoded arguments.
pub struct ShellExecutionContext<'a> {
    /// Host and session facts shared with every tool.
    pub tool: &'a ToolContext,
    /// The managed registry that owns executions.
    pub runtime: Arc<Runtime>,
    /// Permission to run exactly one captured command, when the call is a run.
    pub authority: Option<CommandExecutionAuthority>,
    /// Which captured-command host this workspace uses.
    pub captured_command_host: CapturedCommandHost,
    /// The login shell configured on this machine, when one is known.
    pub login_shell: Option<&'a Path>,
    /// The operating system commands run under.
    pub target_os: TargetOs,
    /// Most command output retained for direct delivery.
    pub max_command_output_bytes: usize,
    /// The tool-result byte ceiling for snapshot formatting.
    pub max_tool_result_bytes: usize,
    /// Default command timeout when a run omits one.
    pub command_timeout_ms: Option<u64>,
    /// Where large command output is spilled.
    pub command_artifacts: Option<Arc<dyn CommandArtifacts>>,
    /// Where replay bytes are spooled for this session.
    pub replay_capability: Option<Arc<dyn ReplaySpoolStore>>,
    /// Cancellation requested by the caller.
    pub cancel_flag: Option<Arc<AtomicBool>>,
    /// Whether to write a stored command record.
    pub publish_command_result: bool,
    /// Whether to write tool-result memory metadata.
    pub publish_tool_result_memory: bool,
    /// Deferred delivery commit, when the caller wants one.
    pub result_commit_sink: Option<&'a mut Option<ResultCommitToken>>,
}

/// What one shell call returned to the model and the session.
#[derive(Debug)]
pub struct ShellCallResult {
    /// The JSON body the model reads.
    pub body: String,
    /// Whether the tool reports this body as a failure.
    pub is_error: bool,
    /// Metadata published alongside the body.
    pub metadata: PublishedMetadata,
}

/// Why a shell call could not run.
#[derive(Debug, thiserror::Error)]
pub enum ShellCallError {
    /// The runtime or authority was not wired.
    #[error("{0}")]
    Unavailable(String),
    /// The runtime refused the call.
    #[error("{0}")]
    Runtime(String),
    /// Finishing the observation failed.
    #[error("{0}")]
    Finish(#[from] FinishError),
    /// The terminal host answered with a structured failure document.
    #[error("{0}")]
    TerminalFailure(String),
    /// The call was cancelled.
    #[error("cancelled")]
    Cancelled,
}
