//! The question an automatic reviewer is asked about one call.

use async_trait::async_trait;
use trogonai_harness_permissions::classification::{
    Action, CommandAction, FileMutationAction, Preimage, ProvenBindings, ReviewRequest, ReviewTurnContext,
    ShellInputAction, ShellInputReceiver, ToolAction, ToolSchema,
};
use trogonai_harness_permissions::prior_tool_results::PriorToolResults;
use trogonai_harness_permissions::target::CallTargets;
use trogonai_harness_types::ToolCall;

use crate::call_target::{CallJudgement, CallTargetError};
use crate::command_admission::CommandContext;
use crate::mutation::PreparedFileMutation;
use crate::run_command::run_command_context;

mod constants;
pub use constants::{COMMAND_ESCALATION, DYNAMIC_ESCALATION, TOOL_ESCALATION};

/// Why a review request could not be built.
#[derive(Debug, thiserror::Error)]
pub enum ReviewSubjectError {
    /// The call is a file mutation and nothing was prepared, so there is no
    /// change to show a reviewer.
    #[error("a file mutation is reviewed as its prepared change")]
    FileMutationNotPrepared,
    /// The call names a command that could not be settled.
    #[error(transparent)]
    Subject(#[from] CallTargetError),
    /// The shell interaction omitted the session identity needed to inspect
    /// its receiver.
    #[error("shell input receiver requires a session_id")]
    ShellInputSessionMissing,
    /// Looking at the receiving shell session was cancelled with the turn.
    #[error("shell input receiver inspection was cancelled")]
    ShellInputInspectionCancelled,
}

/// A copied view of the terminal session that will receive shell input.
///
/// This is the lower, tooling-owned half of the target's
/// `terminal_managed_observer.InputReview`. The concrete terminal observer
/// lives above `trogonai-harness-tooling` in the crate graph, so it returns this value through
/// [`ShellInputReviewObserver`] instead of becoming a dependency here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInputReviewReceiver {
    /// The stable identity of the inspected session.
    pub session_id: String,
    /// The command that launched the session.
    pub launch_command: String,
    /// The session's working directory at inspection time.
    pub cwd: String,
    /// A bounded snapshot of the receiver's untrusted screen text.
    pub screen: String,
}

/// Why a shell input receiver could not be inspected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellInputInspectionError {
    /// The receiving session was unavailable or could not be inspected.
    Unavailable,
    /// The enclosing turn was cancelled while inspecting the receiver.
    Cancelled,
}

/// Supplies host-observed context for interactive shell input review.
#[async_trait(?Send)]
pub trait ShellInputReviewObserver {
    /// Copies the current context of a running terminal session.
    async fn inspect_input(&self, session_id: &str) -> Result<ShellInputReviewReceiver, ShellInputInspectionError>;
}

/// What the reviewer is being asked about, held so the request can borrow it.
#[derive(Debug)]
pub enum ReviewSubject {
    /// A command, settled down to the directory and backend it would run in.
    Command(CommandContext),
    /// Any other tool call, judged by its arguments.
    Tool {
        /// The argument schema, when one was obtainable.
        schema: Option<String>,
        /// Whether this tool arrived over a protocol, which is what makes a
        /// missing schema a hole in the evidence rather than a tool with no
        /// arguments.
        dynamic: bool,
    },
    /// Interactive bytes sent to a running shell session.
    ShellInput {
        /// Host-observed receiver context, absent when inspection was
        /// unavailable.
        receiver: Option<ShellInputReviewReceiver>,
    },
    /// A change to a file, which the caller holds prepared.
    FileMutation,
}

impl ReviewSubject {
    /// What this call is, for review purposes.
    ///
    /// A prepared change outranks everything else: a tool that writes a file is
    /// reviewed as the change it would make, never as the arguments that
    /// describe it, even when the same tool could also run a command.
    ///
    /// # Errors
    ///
    /// Returns [`ReviewSubjectError`] when the call runs a command that cannot
    /// be settled.
    pub async fn of(
        judgement: &CallJudgement<'_>,
        call: &ToolCall,
        arguments: &serde_json::Value,
        file_authorized: bool,
    ) -> Result<Self, ReviewSubjectError> {
        Self::of_with_shell_input_observer(judgement, call, arguments, file_authorized, None).await
    }

    /// What this call is when a terminal receiver can be inspected.
    ///
    /// Receiver inspection is best effort, matching the target: ordinary
    /// observation failures leave incomplete review evidence, while
    /// cancellation aborts request construction.
    pub async fn of_with_shell_input_observer(
        judgement: &CallJudgement<'_>,
        call: &ToolCall,
        arguments: &serde_json::Value,
        file_authorized: bool,
        shell_input_observer: Option<&dyn ShellInputReviewObserver>,
    ) -> Result<Self, ReviewSubjectError> {
        if file_authorized {
            return Ok(Self::FileMutation);
        }
        let dynamic = judgement.registry.get(&call.name).is_none();
        if dynamic {
            return Ok(Self::Tool {
                schema: judgement.dynamic.schema(&call.name).await,
                dynamic: true,
            });
        }
        let runs_command = judgement
            .registry
            .get(&call.name)
            .is_some_and(|tool| tool.uses_command_authority(arguments));
        if runs_command {
            let context = run_command_context(judgement.registry, &call.name, arguments, judgement.command)
                .await
                .map_err(|error| ReviewSubjectError::Subject(error.into()))?;
            return Ok(Self::Command(context));
        }
        if is_shell_input_call(call, arguments) {
            let receiver = match shell_input_observer {
                None => None,
                Some(observer) => {
                    let session_id = arguments
                        .get("session_id")
                        .and_then(serde_json::Value::as_str)
                        .ok_or(ReviewSubjectError::ShellInputSessionMissing)?;
                    match observer.inspect_input(session_id).await {
                        Ok(receiver) => Some(receiver),
                        Err(ShellInputInspectionError::Unavailable) => None,
                        Err(ShellInputInspectionError::Cancelled) => {
                            return Err(ReviewSubjectError::ShellInputInspectionCancelled);
                        }
                    }
                }
            };
            return Ok(Self::ShellInput { receiver });
        }
        Ok(Self::Tool {
            schema: None,
            dynamic: false,
        })
    }

    /// Why a deterministic rule did not settle this call.
    #[must_use]
    pub const fn escalation_reason(&self) -> &'static str {
        match self {
            Self::Command(_) => COMMAND_ESCALATION,
            Self::Tool { dynamic: true, .. } => DYNAMIC_ESCALATION,
            Self::Tool { dynamic: false, .. } | Self::ShellInput { .. } | Self::FileMutation => TOOL_ESCALATION,
        }
    }

    /// The one thing the review is about.
    ///
    /// # Errors
    ///
    /// Returns [`ReviewSubjectError::FileMutationNotPrepared`] when the call
    /// writes a file and no prepared change was handed in.
    pub fn action<'a>(
        &'a self,
        call: &'a ToolCall,
        prepared: Option<&'a PreparedFileMutation<'a>>,
    ) -> Result<Action<'a>, ReviewSubjectError> {
        match self {
            Self::Command(context) => Ok(Action::Command(CommandAction {
                command: &context.command,
                resolved_cwd: &context.resolved_cwd,
                background: context.background,
                target_os: context.target_os,
            })),
            Self::Tool { schema, dynamic } => Ok(Action::Tool(ToolAction {
                tool_name: &call.name,
                arguments_json: &call.arguments_json,
                schema: schema.as_deref().map_or(
                    if *dynamic {
                        ToolSchema::Unavailable
                    } else {
                        ToolSchema::NotNeeded
                    },
                    ToolSchema::Known,
                ),
            })),
            Self::ShellInput { receiver } => Ok(Action::ShellInput(ShellInputAction {
                arguments_json: &call.arguments_json,
                receiver: receiver.as_ref().map(|receiver| ShellInputReceiver {
                    session_id: &receiver.session_id,
                    launch_command: &receiver.launch_command,
                    cwd: &receiver.cwd,
                    screen: &receiver.screen,
                }),
            })),
            Self::FileMutation => {
                let prepared = prepared.ok_or(ReviewSubjectError::FileMutationNotPrepared)?;
                Ok(Action::FileMutation(FileMutationAction {
                    tool_name: &call.name,
                    display_path: prepared.display_path(),
                    preimage: match prepared.preimage() {
                        trogonai_harness_contracts::Preimage::Absent => Preimage::Absent,
                        trogonai_harness_contracts::Preimage::Present { .. } => Preimage::Present,
                    },
                    review: prepared.review(),
                }))
            }
        }
    }

    /// The complete question, ready to put to a reviewer.
    ///
    /// # Errors
    ///
    /// Returns [`ReviewSubjectError::FileMutationNotPrepared`] for the same
    /// reason [`ReviewSubject::action`] does.
    pub fn request<'a>(
        &'a self,
        call: &'a ToolCall,
        prepared: Option<&'a PreparedFileMutation<'a>>,
        review_turn: ReviewTurnContext<'a>,
        targets: &'a CallTargets,
        proven_bindings: ProvenBindings,
    ) -> Result<ReviewRequest<'a>, ReviewSubjectError> {
        Ok(ReviewRequest {
            review_turn,
            proven_bindings,
            targets,
            action: self.action(call, prepared)?,
            prior_tool_results: PriorToolResults::default(),
        })
    }

    /// Builds the complete question, including bindings admission could prove.
    pub async fn request_with_proven_bindings<'a>(
        &'a self,
        call: &'a ToolCall,
        prepared: Option<&'a PreparedFileMutation<'a>>,
        review_turn: ReviewTurnContext<'a>,
        targets: &'a CallTargets,
        files: &dyn trogonai_harness_host::FileSystem,
    ) -> Result<ReviewRequest<'a>, ReviewSubjectError> {
        let action = self.action(call, prepared)?;
        let proven_bindings = crate::proven_bindings::proven_bindings_for_action(&action, files).await;
        self.request(call, prepared, review_turn, targets, proven_bindings)
    }
}

/// Whether this registered call sends non-empty input to a shell session.
///
/// Registration is established by the caller before this helper is reached.
/// The literal shell name preserves the target's guard against another
/// terminal-shaped tool being classified as shell input.
fn is_shell_input_call(call: &ToolCall, arguments: &serde_json::Value) -> bool {
    call.name.as_str() == "shell"
        && arguments.get("action").and_then(serde_json::Value::as_str) == Some("interact")
        && arguments
            .get("chars")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|chars| !chars.is_empty())
}
