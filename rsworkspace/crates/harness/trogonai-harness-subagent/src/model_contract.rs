//! The model-facing contract for managed subagent run and message requests.

use trogonai_harness_commands::model_search::fuzzy_model_score;
use trogonai_harness_text::ascii::contains_ignore_case;
use trogonai_harness_tooling::subagent_label::SteeringDelivery;
use trogonai_harness_types::ModelId;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::hash::{ContentHash, ContentHasher};

use crate::command::{Command, CreateCommand};
use crate::configuration::{ChildAccess, ChildIsolation};
use crate::lifecycle::Mode;
use crate::limits::{MAX_MESSAGE_BYTES, MAX_MODEL_BYTES, MAX_PROMPT_BYTES};
use crate::validation::{valid_agent_name, valid_instructions, validate_model, within_bounded_text};

/// What a managed request does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Start a one-off child for one task.
    Run,
    /// Talk to a persistent child by name.
    Message,
}

/// A run request before validation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunInput {
    /// What the child should do.
    pub task: String,
    /// Which model to seed the child with.
    pub model: Option<String>,
    /// Which effort to seed the child with.
    pub effort: Option<String>,
    /// Which of the parent's tools the child may reach, or all of them when
    /// nobody said.
    pub access: Option<ChildAccess>,
    /// Whether the child works in its own worktree, or the parent's checkout
    /// when nobody said.
    pub isolation: Option<ChildIsolation>,
}

/// A message request before validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageInput {
    /// Which persistent agent to address.
    pub agent: String,
    /// Updated instructions, when the request carries them.
    pub instructions: Option<String>,
    /// What to say.
    pub message: String,
    /// Which model to seed the child with.
    pub model: Option<String>,
    /// Which effort to seed the child with.
    pub effort: Option<String>,
}

/// A request before validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestInput {
    /// Start a one-off child.
    Run(RunInput),
    /// Talk to a persistent child.
    Message(MessageInput),
}

/// Creation-time routing overrides carried by a request.
///
/// Both default to the parent's values; overrides apply only when a child
/// session is created.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Override {
    /// Which model to seed a new child with.
    pub model: Option<ModelId>,
    /// Which effort to seed a new child with.
    pub effort: Option<ReasoningEffort>,
}

impl Override {
    /// Whether either override is present.
    #[must_use]
    pub fn present(&self) -> bool {
        self.model.is_some() || self.effort.is_some()
    }
}

/// A validated managed request.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ModelRequest {
    /// Start a one-off child.
    Run {
        /// What the child should do.
        task: String,
        /// Which model to seed the child with.
        model: Option<ModelId>,
        /// Which effort to seed the child with.
        effort: Option<ReasoningEffort>,
        /// Which of the parent's tools the child may reach.
        ///
        /// Left out when full, so that a request written down before access
        /// could be chosen reads back as the full request it was.
        #[serde(default, skip_serializing_if = "ChildAccess::is_full")]
        access: ChildAccess,
        /// Whether the child works in its own worktree.
        ///
        /// Left out when shared, for the same reason as the access.
        #[serde(default, skip_serializing_if = "ChildIsolation::is_shared")]
        isolation: ChildIsolation,
    },
    /// Talk to a persistent child.
    Message {
        /// Which persistent agent to address.
        agent: String,
        /// Updated instructions, when the request carried them.
        instructions: Option<String>,
        /// What to say.
        message: String,
        /// Which model to seed the child with.
        model: Option<ModelId>,
        /// Which effort to seed the child with.
        effort: Option<ReasoningEffort>,
    },
}

impl ModelRequest {
    /// Which branch this request takes.
    #[must_use]
    pub const fn action(&self) -> Action {
        match self {
            Self::Run { .. } => Action::Run,
            Self::Message { .. } => Action::Message,
        }
    }

    /// The persistent agent name, when this is a message request.
    #[must_use]
    pub fn agent_name(&self) -> Option<&str> {
        match self {
            Self::Run { .. } => None,
            Self::Message { agent, .. } => Some(agent.as_str()),
        }
    }

    /// The creation-time overrides this request carries.
    #[must_use]
    pub fn override_(&self) -> Override {
        match self {
            Self::Run { model, effort, .. } | Self::Message { model, effort, .. } => Override {
                model: model.clone(),
                effort: effort.clone(),
            },
        }
    }

    /// Which of the parent's tools the child this request starts may reach.
    ///
    /// A message request always answers full: it cannot choose an access, so
    /// a persistent child it creates gets what a child always got.
    #[must_use]
    pub const fn access(&self) -> ChildAccess {
        match self {
            Self::Run { access, .. } => *access,
            Self::Message { .. } => ChildAccess::Full,
        }
    }

    /// Whether the child this request starts works in its own worktree.
    ///
    /// A message request always answers shared, as it does for access.
    #[must_use]
    pub const fn isolation(&self) -> ChildIsolation {
        match self {
            Self::Run { isolation, .. } => *isolation,
            Self::Message { .. } => ChildIsolation::Shared,
        }
    }

    /// The task text for a run request.
    #[must_use]
    pub fn run_task(&self) -> Option<&str> {
        match self {
            Self::Run { task, .. } => Some(task.as_str()),
            Self::Message { .. } => None,
        }
    }

    /// The message text for a message request.
    #[must_use]
    pub fn message_text(&self) -> Option<&str> {
        match self {
            Self::Run { .. } => None,
            Self::Message { message, .. } => Some(message.as_str()),
        }
    }
}

/// Something wrong with a managed request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ModelValidationError {
    /// The task was empty, too long, or carried a NUL.
    #[error("that is not a task")]
    InvalidTask,
    /// The agent name was not one a persistent child may carry.
    #[error("that is not an agent")]
    InvalidAgent,
    /// The instructions were empty, too long, or carried a NUL.
    #[error("that is not instructions")]
    InvalidInstructions,
    /// The message was empty, too long, or carried a NUL.
    #[error("that is not a message")]
    InvalidMessage,
    /// The model was empty, too long, or carried a NUL.
    #[error("that is not a model")]
    InvalidModel,
    /// The effort was not one the runtime recognizes.
    #[error("that is not an effort")]
    InvalidEffort,
}

impl ModelValidationError {
    /// The code this refusal is reported to the model under.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidTask => "invalid_task",
            Self::InvalidAgent => "invalid_agent",
            Self::InvalidInstructions => "invalid_instructions",
            Self::InvalidMessage => "invalid_message",
            Self::InvalidModel => "invalid_model",
            Self::InvalidEffort => "invalid_effort",
        }
    }
}

/// Maps one manager command to a managed request when the semantics align.
///
/// One-off creation maps to [`Action::Run`]. Other branches keep using the
/// full manager API through [`crate::tool_host::Runtime::execute`].
#[must_use]
pub fn managed_request_from_command(command: &Command) -> Option<ModelRequest> {
    match command {
        Command::Create(CreateCommand {
            mode: Mode::OneOff,
            prompt: Some(prompt),
            configuration,
            ..
        }) => {
            let input = RequestInput::Run(RunInput {
                access: Some(configuration.access),
                isolation: Some(configuration.isolation),
                task: prompt.clone(),
                model: configuration.model.as_ref().map(|model| model.as_str().to_owned()),
                effort: configuration.effort.as_ref().map(|effort| effort.label().to_owned()),
            });
            validate_request(input).ok()
        }
        _ => None,
    }
}

/// Validates one managed request.
///
/// # Errors
///
/// [`ModelValidationError`] when any field fails the contract.
pub fn validate_request(input: RequestInput) -> Result<ModelRequest, ModelValidationError> {
    match input {
        RequestInput::Run(value) => {
            if !within_bounded_text(&value.task, MAX_PROMPT_BYTES) {
                return Err(ModelValidationError::InvalidTask);
            }
            let effort = validate_override_text(value.model.as_deref(), value.effort.as_deref())?;
            Ok(ModelRequest::Run {
                access: value.access.unwrap_or_default(),
                isolation: value.isolation.unwrap_or_default(),
                task: value.task,
                model: value
                    .model
                    .as_deref()
                    .map(validate_model)
                    .transpose()
                    .map_err(|_| ModelValidationError::InvalidModel)?,
                effort,
            })
        }
        RequestInput::Message(value) => {
            if !valid_agent_name(&value.agent) {
                return Err(ModelValidationError::InvalidAgent);
            }
            if let Some(instructions) = value.instructions.as_deref()
                && (instructions.is_empty() || !valid_instructions(instructions))
            {
                return Err(ModelValidationError::InvalidInstructions);
            }
            if !within_bounded_text(&value.message, MAX_MESSAGE_BYTES) {
                return Err(ModelValidationError::InvalidMessage);
            }
            let effort = validate_override_text(value.model.as_deref(), value.effort.as_deref())?;
            Ok(ModelRequest::Message {
                agent: value.agent,
                instructions: value.instructions,
                message: value.message,
                model: value
                    .model
                    .as_deref()
                    .map(validate_model)
                    .transpose()
                    .map_err(|_| ModelValidationError::InvalidModel)?,
                effort,
            })
        }
    }
}

fn validate_override_text(
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Option<ReasoningEffort>, ModelValidationError> {
    if let Some(raw) = model
        && !within_bounded_text(raw, MAX_MODEL_BYTES)
    {
        return Err(ModelValidationError::InvalidModel);
    }
    if let Some(raw) = effort {
        return raw
            .parse::<ReasoningEffort>()
            .map(Some)
            .map_err(|_| ModelValidationError::InvalidEffort);
    }
    Ok(None)
}

/// Whether a child is one-off or persistent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagedChildKind {
    /// One prompt, then done.
    OneOff,
    /// Stays available for more work.
    Persistent,
}

/// Where a child is in its managed lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagedChildPhase {
    /// Alive with nothing underway.
    Idle,
    /// Working.
    Running,
    /// Stopped on a permission nobody has answered.
    AwaitingApproval,
    /// Stopped part way through.
    Interrupted,
    /// Nothing more will happen without a new request.
    Finished,
}

/// What a planner knows about an existing child.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ManagedSnapshot {
    /// Whether the child is one-off or persistent.
    pub kind: ManagedChildKind,
    /// Where it is in its lifecycle.
    pub phase: ManagedChildPhase,
}

/// Why a message request cannot proceed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RejectCode {
    /// The child is no longer available.
    ChildUnavailable,
    /// The child is busy with other work.
    ChildBusy,
    /// The target is not a persistent child.
    ChildNotPersistent,
}

impl RejectCode {
    /// The stable refusal code the managed tool path encodes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ChildUnavailable => "child_unavailable",
            Self::ChildBusy => "child_busy",
            Self::ChildNotPersistent => "child_not_persistent",
        }
    }
}

/// What should happen to a validated request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Plan {
    /// Create a one-off child.
    CreateOneOff,
    /// Create a persistent child.
    CreatePersistent,
    /// Continue an existing persistent child.
    ContinuePersistent,
    /// Deliver feedback to a running persistent child.
    SteerPersistent,
    /// Refuse the request.
    Reject(RejectCode),
}

/// Derives what should happen to one validated request.
#[must_use]
pub fn plan(request: ModelRequest, snapshot: Option<ManagedSnapshot>) -> Plan {
    match request {
        ModelRequest::Run { .. } => Plan::CreateOneOff,
        ModelRequest::Message { instructions, .. } => match snapshot {
            Some(child) => match child.kind {
                ManagedChildKind::OneOff => Plan::Reject(RejectCode::ChildNotPersistent),
                ManagedChildKind::Persistent => match child.phase {
                    ManagedChildPhase::Idle | ManagedChildPhase::Interrupted => Plan::ContinuePersistent,
                    ManagedChildPhase::Running | ManagedChildPhase::AwaitingApproval => {
                        if instructions.is_some() {
                            Plan::Reject(RejectCode::ChildBusy)
                        } else {
                            Plan::SteerPersistent
                        }
                    }
                    ManagedChildPhase::Finished => Plan::Reject(RejectCode::ChildUnavailable),
                },
            },
            None => Plan::CreatePersistent,
        },
    }
}

mod constants;

use constants::REQUEST_DOMAIN;
pub use constants::{MAX_MODEL_MATCH_CANDIDATES, STEERING_PENDING_RESULT};

/// Fingerprints one validated managed request.
#[must_use]
pub fn request_fingerprint(request: &ModelRequest) -> ContentHash {
    let mut hasher = ContentHasher::new();
    hasher.update(REQUEST_DOMAIN);
    hasher.update(request.action().label().as_bytes());
    hasher.update(b"\x00");
    match request {
        ModelRequest::Run { task, .. } => hasher.update(task.as_bytes()),
        ModelRequest::Message {
            agent,
            instructions,
            message,
            ..
        } => {
            hasher.update(agent.as_bytes());
            hasher.update(b"\x00");
            if let Some(text) = instructions {
                hasher.update(b"\x01");
                hasher.update(text.as_bytes());
            } else {
                hasher.update(b"\x00");
            }
            hasher.update(b"\x00");
            hasher.update(message.as_bytes());
        }
    }
    let override_ = request.override_();
    if override_.present() {
        hasher.update(b"\x00\x01");
        if let Some(model) = override_.model.as_ref() {
            hasher.update(b"\x01");
            hasher.update(model.as_str().as_bytes());
        } else {
            hasher.update(b"\x00");
        }
        hasher.update(b"\x00");
        if let Some(effort) = override_.effort.as_ref() {
            hasher.update(b"\x01");
            hasher.update(effort.label().as_bytes());
        } else {
            hasher.update(b"\x00");
        }
    }
    // Hashed only when narrowed, so that a request that never named an access
    // fingerprints as it did before access could be chosen and an operation
    // committed back then still replays.
    let access = request.access();
    if !access.is_full() {
        hasher.update(b"\x00\x02");
        hasher.update(access.label().as_bytes());
    }
    // Likewise only when isolated: two runs that differ only in where their
    // changes land are different operations.
    let isolation = request.isolation();
    if !isolation.is_shared() {
        hasher.update(b"\x00\x03");
        hasher.update(isolation.label().as_bytes());
    }
    hasher.finish()
}

impl Action {
    const fn label(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Message => "message",
        }
    }
}

/// The document a model-facing managed call is answered with.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelContractResult {
    /// Whether the request succeeded.
    pub ok: bool,
    /// Whether the child is still running and the answer is provisional.
    pub pending: bool,
    /// Text the model may read alongside the status.
    pub result: Option<String>,
    /// Why the request failed, when it did.
    pub error_code: Option<String>,
    /// How feedback was delivered, when this answer is a steering receipt.
    pub delivery: Option<SteeringDelivery>,
}

/// Builds the model-facing answer for one steering delivery receipt.
#[must_use]
pub fn feedback_result(delivery: SteeringDelivery) -> ModelContractResult {
    ModelContractResult {
        ok: delivery != SteeringDelivery::NotApplied,
        delivery: Some(delivery),
        result: Some(match delivery {
            SteeringDelivery::Queued => {
                "Feedback queued for the running child. Its result will arrive automatically.".to_owned()
            }
            SteeringDelivery::Applied => {
                "Feedback consumed at the child's safe boundary. This is not a task-completion result.".to_owned()
            }
            SteeringDelivery::NotApplied => "Feedback was not applied before the child stopped.".to_owned(),
        }),
        error_code: if delivery == SteeringDelivery::NotApplied {
            Some("feedback_not_applied".to_owned())
        } else {
            None
        },
        ..ModelContractResult::default()
    }
}

/// Encodes one model-facing answer as JSON.
#[must_use]
pub fn encode_result_alloc(result: &ModelContractResult) -> String {
    let ok = if result.ok { "true" } else { "false" };
    let result_json = result.result.as_ref().map_or("null".to_owned(), |text| {
        serde_json::to_string(text).unwrap_or_else(|_| "null".to_owned())
    });
    let error_code = result.error_code.as_ref().map_or("null".to_owned(), |code| {
        let bounded = if code.len() > crate::outcome::MAX_ERROR_CODE_BYTES {
            trogonai_harness_text::boundary::prefix_by_bytes(code, crate::outcome::MAX_ERROR_CODE_BYTES)
        } else {
            code.as_str()
        };
        serde_json::to_string(bounded).unwrap_or_else(|_| "null".to_owned())
    });
    let delivery = result.delivery.map_or(String::new(), |delivery| {
        let tag = match delivery {
            SteeringDelivery::Queued => "queued",
            SteeringDelivery::Applied => "applied",
            SteeringDelivery::NotApplied => "not_applied",
        };
        format!(",\"delivery\":\"{tag}\"")
    });
    if result.pending {
        format!("{{\"ok\":{ok},\"result\":{result_json},\"error_code\":{error_code},\"pending\":true{delivery}}}")
    } else {
        format!("{{\"ok\":{ok},\"result\":{result_json},\"error_code\":{error_code}{delivery}}}")
    }
}

/// Outcome of matching a requested model override against the cached catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelCatalogMatch {
    /// No catalog entries were available; the override passes through unchanged.
    NoCatalog,
    /// Exactly one catalog entry is the best match.
    Matched(ModelId),
    /// Several entries tie as the best confident match.
    Ambiguous(Vec<ModelId>),
    /// No confident match; carries close but inconclusive entries (may be empty).
    Unknown(Vec<ModelId>),
}

/// Matches a model override against catalog IDs using the same scoring as
/// interactive `/model` selection. Exact (case-insensitive) IDs and unique
/// confident matches resolve; confident ties and weak matches do not.
#[must_use]
pub fn match_catalog_model(ids: &[ModelId], query: &str) -> ModelCatalogMatch {
    if ids.is_empty() {
        return ModelCatalogMatch::NoCatalog;
    }
    if let Some(exact) = ids.iter().find(|id| id.as_str().eq_ignore_ascii_case(query)) {
        return ModelCatalogMatch::Matched(exact.clone());
    }

    // Confident matches contain the query verbatim (case-insensitive). Every
    // `fuzzy_model_score` band that may resolve (prefix, substring, suffix
    // after the provider slash) requires substring membership, while its
    // weaker token and subsequence bands can reach the same numeric scores
    // without it, so a score threshold alone would let scrambled
    // paraphrases resolve.
    let mut confident_best = 0i32;
    let mut confident_count = 0usize;
    let mut confident_id: Option<&ModelId> = None;
    let mut weak_best = 0i32;
    for id in ids {
        let score = fuzzy_model_score(id.as_str(), query);
        if contains_ignore_case(id.as_str(), query) {
            if confident_id.is_none() || score > confident_best {
                confident_best = score;
                confident_count = 1;
                confident_id = Some(id);
            } else if score == confident_best {
                confident_count += 1;
            }
        } else if score > weak_best {
            weak_best = score;
        }
    }

    if let Some(id) = confident_id {
        if confident_count == 1 {
            return ModelCatalogMatch::Matched(id.clone());
        }
        return ModelCatalogMatch::Ambiguous(collect_scored_matches(ids, query, confident_best, true));
    }
    if weak_best == 0 {
        return ModelCatalogMatch::Unknown(Vec::new());
    }
    ModelCatalogMatch::Unknown(collect_scored_matches(ids, query, weak_best, false))
}

/// Collects up to [`MAX_MODEL_MATCH_CANDIDATES`] IDs at the target score,
/// optionally restricted to substring matches.
fn collect_scored_matches(ids: &[ModelId], query: &str, target_score: i32, require_substring: bool) -> Vec<ModelId> {
    let mut out = Vec::new();
    for id in ids {
        if out.len() == MAX_MODEL_MATCH_CANDIDATES {
            break;
        }
        if require_substring && !contains_ignore_case(id.as_str(), query) {
            continue;
        }
        if fuzzy_model_score(id.as_str(), query) != target_score {
            continue;
        }
        out.push(id.clone());
    }
    out
}

#[cfg(test)]
mod tests;
