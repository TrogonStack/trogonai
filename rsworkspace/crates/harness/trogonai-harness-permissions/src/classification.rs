//! The vocabulary an automatic permission review answers in.

use trogonai_harness_text::FileReview;
use trogonai_harness_types::{Message, ModelId, ToolCallId, ToolName};

use crate::command_effect::TargetOs;
use crate::prior_tool_results::PriorToolResults;
use crate::root_context::RootUserContext;
use crate::target::CallTargets;

pub use trogonai_harness_contracts::review::{MAX_RATIONALE_BYTES, Rationale, RationaleError, Risk};

/// What the host does with the reviewed call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Decision {
    /// No concrete security concern was found.
    Clear,
    /// Concrete prompt injection or malicious activity was found.
    Caution,
}

impl Decision {
    /// Both answers, in the order a reviewer is shown them.
    pub const EVERY: [Self; 2] = [Self::Clear, Self::Caution];

    /// The name this decision answers to on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::Caution => "caution",
        }
    }

    /// Reads a decision a reviewer named, or refuses a name that is not one.
    #[must_use]
    pub fn from_wire(name: &str) -> Option<Self> {
        match name {
            "clear" => Some(Self::Clear),
            "caution" => Some(Self::Caution),
            _ => None,
        }
    }
}

/// How much context a review is shown about trusted user intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReviewView {
    /// Only the action and its evidence.
    Normal,
    /// Bounded canonical root requests beside the action.
    Contextual,
}

impl ReviewView {
    /// The name this view answers to in a review packet.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Contextual => "contextual",
        }
    }
}

/// Chooses the review view from normalized action and origin facts alone.
#[must_use]
pub fn select_review_view(request: &ReviewRequest<'_>) -> ReviewView {
    if matches!(request.review_turn.origin, ReviewOrigin::Subagent) {
        return ReviewView::Contextual;
    }
    match &request.action {
        Action::Command(_) | Action::ShellInput(_) => ReviewView::Contextual,
        Action::FileMutation(_) => ReviewView::Normal,
        Action::Tool(tool) => {
            if matches!(tool.schema, ToolSchema::Unavailable) {
                ReviewView::Contextual
            } else {
                ReviewView::Normal
            }
        }
    }
}

/// One reviewer's complete answer about one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// How much damage the call could do.
    pub risk: Risk,
    /// Whether the action is clear or needs caution.
    pub decision: Decision,
    /// Why the reviewer decided that.
    pub rationale: Rationale,
}

/// A command the reviewer is being asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandAction<'a> {
    /// The command line, as it would run.
    pub command: &'a str,
    /// The directory it would run in, already resolved.
    pub resolved_cwd: &'a str,
    /// Whether it would run detached from the turn.
    pub background: bool,
    /// The operating system it would run on.
    pub target_os: TargetOs,
}

/// Whether the file a mutation targets existed before the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Preimage {
    /// The call creates the file.
    Absent,
    /// The call rewrites a file that is already there.
    Present,
}

impl Preimage {
    /// The name this answers to in a review packet.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Present => "present",
        }
    }
}

/// A file mutation the reviewer is being asked about.
///
/// They are the review's own counts, read through [`FileReview::additions`] and
/// [`FileReview::deletions`], so there is no second copy to disagree with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMutationAction<'a> {
    /// The tool that would write the file.
    pub tool_name: &'a ToolName,
    /// The path as a person would recognize it.
    pub display_path: &'a str,
    /// Whether the file is there already.
    pub preimage: Preimage,
    /// The change itself, which the reviewer is shown line by line.
    pub review: &'a FileReview<'a>,
}

/// What the reviewer is told about the tool's argument schema.
///
/// Two fields with one meaningless combination are one three-valued answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolSchema<'a> {
    /// The schema, as the reviewer will be shown it.
    Known(&'a str),
    /// A tool whose schema should have been available and was not. The
    /// reviewer is told the evidence is missing rather than left to infer that
    /// the tool has no arguments.
    Unavailable,
    /// A tool the reviewer is not owed a schema for.
    NotNeeded,
}

/// Any other tool call the reviewer is being asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolAction<'a> {
    /// The tool the model asked for.
    pub tool_name: &'a ToolName,
    /// The arguments it asked for, as the model wrote them.
    pub arguments_json: &'a str,
    /// What is known about the tool's schema.
    pub schema: ToolSchema<'a>,
}

/// The terminal session receiving interactive shell input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInputReceiver<'a> {
    /// The stable identity of the owned terminal session.
    pub session_id: &'a str,
    /// The command that launched the session.
    pub launch_command: &'a str,
    /// The session's working directory at inspection time.
    pub cwd: &'a str,
    /// A bounded snapshot of the receiver's untrusted screen text.
    pub screen: &'a str,
}

/// Input that will be sent to an existing terminal session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInputAction<'a> {
    /// The shell tool arguments, exactly as the model wrote them.
    pub arguments_json: &'a str,
    /// Host-observed context for the session receiving the input.
    ///
    /// Absence makes the review evidence incomplete.
    pub receiver: Option<ShellInputReceiver<'a>>,
}

/// The one thing a review is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action<'a> {
    /// A command.
    Command(CommandAction<'a>),
    /// Interactive input sent to an existing terminal session.
    ShellInput(ShellInputAction<'a>),
    /// A prepared file mutation.
    FileMutation(FileMutationAction<'a>),
    /// Any other tool call.
    Tool(ToolAction<'a>),
}

/// Whose turn asked for the reviewed call.
///
/// A turn that never said is the person's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ReviewOrigin {
    /// The person's own agent.
    #[default]
    Root,
    /// An agent the person's agent started.
    Subagent,
}

impl ReviewOrigin {
    /// The name this origin answers to in a review packet.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Subagent => "subagent",
        }
    }
}

/// Borrowed view of the model turn the reviewed call came from.
///
/// Every borrow must outlive the review.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReviewTurnContext<'a> {
    /// The model that asked for the call.
    pub model: &'a ModelId,
    /// The assistant message the call was requested in.
    pub pending_assistant: &'a Message,
    /// Which of that message's calls is under review.
    pub target_call_id: &'a ToolCallId,
    /// Whose turn this is.
    pub origin: ReviewOrigin,
    /// Whether another review attempt may still be made this turn.
    pub review_attempt_available: bool,
    /// Canonical root-user context for contextual security review.
    pub trusted_root_context: &'a str,
    /// Current-turn messages used only to derive prior tool-result provenance.
    pub current_turn_untrusted_messages: &'a [Message],
    /// Exactly what the person asked for on this turn.
    ///
    /// Callers outside automatic review still populate this while contextual
    /// review reads [`Self::trusted_root_context`] instead.
    pub current_root_request: &'a str,
    /// Where the model calls the review makes are written down.
    pub calls: crate::review_calls::ReviewCalls<'a>,
}

/// Where a turn's review gets its authority.
///
/// Only what the person asked for authorizes anything. A root agent's prompt is
/// the person speaking, so the prompt is the request. A subagent's prompt was
/// written by a model, so quoting it back would let one model authorize its own
/// work: a child is told separately what the person said, and that is what its
/// reviews are weighed against.
#[derive(Debug, Clone, Copy)]
pub struct RootRequestSource<'a> {
    /// Whose turn this is.
    pub origin: ReviewOrigin,
    /// Whether this turn's prompt was handed down as the person's own words.
    pub current_prompt_is_root_authority: bool,
    /// What the person asked for, as a child was told it.
    pub root_context: Option<&'a RootUserContext>,
    /// What the person said, in the order they said it.
    pub root_user_messages: &'a [String],
}

impl<'a> RootRequestSource<'a> {
    /// The request this turn's reviews may treat as authority.
    ///
    /// A child with neither a context nor anything the person said is left with
    /// no request at all, which is the honest answer: nothing here is authority
    /// by default.
    #[must_use]
    pub fn current_request(&self, current_prompt: &'a str) -> &'a str {
        if matches!(self.origin, ReviewOrigin::Root) || self.current_prompt_is_root_authority {
            return current_prompt;
        }
        if let Some(context) = self.root_context {
            return context.current_request();
        }
        self.root_user_messages.last().map_or("", String::as_str)
    }

    /// The turn one call's review is put in terms of.
    #[must_use]
    pub fn review_turn(
        &self,
        model: &'a ModelId,
        pending_assistant: &'a Message,
        target_call_id: &'a ToolCallId,
        current_prompt: &'a str,
    ) -> ReviewTurnContext<'a> {
        ReviewTurnContext {
            model,
            pending_assistant,
            target_call_id,
            origin: self.origin,
            review_attempt_available: true,
            trusted_root_context: "",
            current_turn_untrusted_messages: &[],
            current_root_request: self.current_request(current_prompt),
            calls: crate::review_calls::ReviewCalls::unrecorded(),
        }
    }
}

/// Facts admission could prove about the call before asking a reviewer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProvenBindings {
    /// The branch the worktree is on when a direct `git push` names it.
    pub current_branch: Option<String>,
    /// What the repository's own git config makes git run, one setting or
    /// hook per line, when the command runs git. None of it appears in the
    /// command line, and all of it runs when the command does.
    pub repository_git_programs: Vec<String>,
    /// Whether `repository_git_programs` may leave something out: a config
    /// too large to read, more entries than are listed, or a command whose
    /// repository could not be told from its text. A partial list is not one
    /// a reviewer may allow on.
    pub repository_git_programs_incomplete: bool,
}

/// One complete question put to a reviewer.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewRequest<'a> {
    /// The turn the call came from.
    pub review_turn: ReviewTurnContext<'a>,
    /// What admission could prove about the call before review.
    pub proven_bindings: ProvenBindings,
    /// Completed tool results from the same turn, selected for the reviewer.
    pub prior_tool_results: PriorToolResults<'a>,
    /// Everything the call names, and what each name is to it.
    pub targets: &'a CallTargets,
    /// The call itself.
    pub action: Action<'a>,
}

#[cfg(test)]
mod tests;
