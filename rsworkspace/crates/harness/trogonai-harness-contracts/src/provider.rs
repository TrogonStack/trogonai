//! The model-provider contract.
//!
//! All of that is one [`Stream`] here. The event enum replaces the callbacks,
//! ownership replaces `ResultOwnership`, and dropping the stream replaces the
//! cancel flag, so cancellation cannot be forgotten at a call site.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::str::FromStr;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use trogonai_harness_images::VerifiedSnapshot;

use trogonai_harness_types::{
    EffortName, ImageAttachment, McpToolBinding, Message, ModelId, ProviderCompletion, Role, ToolCallId, ToolName,
};

use crate::tool::ToolSpec;

mod constants;
use constants::QUOTA_EXHAUSTED_CODES;

/// Whether the model must, may, or must not call a tool this turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoice {
    /// The model decides.
    #[default]
    Auto,
    /// The model must not call tools.
    None,
    /// The model must call at least one tool.
    Required,
    /// The model must call this specific tool.
    Named(ToolName),
}

/// A configured string that named no tool choice.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a tool choice trogonai knows")]
pub struct UnknownToolChoiceError(pub String);

impl ToolChoice {
    /// The spelling written back to configuration.
    ///
    /// [`Self::Named`] answers with the tool's own name, which is the only
    /// thing it could answer with and is not a value [`Self::from_str`] takes
    /// back: naming a tool is a choice made in code, not in a config file.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Auto => "auto",
            Self::None => "none",
            Self::Required => "required",
            Self::Named(name) => name.as_str(),
        }
    }
}

impl FromStr for ToolChoice {
    type Err = UnknownToolChoiceError;

    /// Accepts the configured spellings in any case.
    ///
    /// `types.ToolChoice.parse` knows only `auto` and `none` because the
    /// reference enum holds only those two. `required` is spelled here for the
    /// same reason it exists here: a caller that can express the choice should
    /// be able to configure it.
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        for candidate in [Self::Auto, Self::None, Self::Required] {
            if raw.eq_ignore_ascii_case(candidate.label()) {
                return Ok(candidate);
            }
        }
        Err(UnknownToolChoiceError(raw.to_owned()))
    }
}

/// Whether the model may be sent images this turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VisionMode {
    /// The model cannot accept images; attachments are dropped before sending.
    #[default]
    Unavailable,
    /// The model accepts images alongside text.
    Optional,
    /// The turn is meaningless without its images.
    Required,
}

/// Which layer is allowed to retry a failed attempt.
///
/// A transport that retries underneath an agent that is also retrying multiplies
/// the attempts, and every one of them may be billed. Exactly one layer owns the
/// decision, and this says which.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AttemptOwner {
    /// The transport retries; the agent sees one attempt.
    #[default]
    Transport,
    /// The agent retries; the transport must deliver the failure as-is.
    Agent,
}

/// A schema the model is required to answer in.
#[derive(Debug, Clone, PartialEq)]
pub struct StructuredResponseFormat {
    /// Name of the format, as the provider advertises it back.
    pub name: String,
    /// What the format is for, sent to the model.
    pub description: String,
    /// JSON Schema the answer must satisfy.
    pub schema: serde_json::Value,
}

/// How protocols without a separate error field present a failed operation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolErrorPresentation {
    /// Mark failures for tools whose text alone does not distinguish success.
    #[default]
    Prefixed,
    /// The tool supplies its own complete diagnostic.
    Verbatim,
}

/// Where the configured Responses endpoint receives system instructions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResponsesInstructions {
    /// Open the cached conversation with developer content.
    #[default]
    Developer,
    /// Send the API's separate instructions field.
    TopLevel,
}

/// Which Responses message representation to send.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResponsesMessages {
    /// Use the ordinary input and completed assistant items.
    #[default]
    Standard,
    /// Tag input messages and leave completion status implicit.
    Explicit,
}

/// Whether to repeat the model's known output ceiling on the wire.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResponsesOutputLimit {
    /// Send every requested ceiling.
    #[default]
    Explicit,
    /// Leave the catalog default implicit, preserving other limits.
    OmitModelDefault,
    /// Let the provider fit a catalog-default reply to the remaining context
    /// window. Explicit request limits and standalone summary limits still apply.
    ProviderWindow,
}

/// How to spell an opaque 128-bit session cache partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponsesCacheFormat {
    /// Thirty-two hexadecimal digits.
    Compact,
    /// Hexadecimal groups of eight, four, four, four and twelve digits.
    Hyphenated,
}

/// Independent wire choices for configured OpenAI Responses providers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResponsesPresentation {
    /// Placement of system instructions.
    pub instructions: ResponsesInstructions,
    /// Message representation for conversation history.
    pub messages: ResponsesMessages,
    /// Let the endpoint decide how to interpret omitted strictness.
    pub omit_tool_strict: bool,
    /// Leave automatic tool selection implicit.
    pub implicit_auto_choice: bool,
    /// Request effort without a reasoning summary.
    pub omit_reasoning_summary: bool,
    /// Whether to repeat the model's known output ceiling.
    pub output_limit: ResponsesOutputLimit,
    /// Opt in to a session-scoped prompt cache key.
    pub session_cache: Option<ResponsesCacheFormat>,
    /// Parallelism preference when the provider supplies none.
    pub parallel_tool_calls: Option<bool>,
    /// Include the empty tool list on a tool-free request.
    pub include_empty_tools: bool,
    /// Retain provider item identities for same-route replay.
    pub replay_item_ids: bool,
    /// Present a runtime-authored step status as a developer message.
    pub developer_status: bool,
}

/// A 128-bit opaque cache partition, as compact or hyphenated hex.
#[derive(Clone, PartialEq, Eq)]
pub struct ResponsesCacheKey(String);

impl ResponsesCacheKey {
    /// Accept only the two supported representations of a cache partition.
    #[must_use]
    pub fn new(raw: &str) -> Option<Self> {
        let hyphenated = raw.len() == 36;
        if (raw.len() == 32 || hyphenated)
            && raw.bytes().enumerate().all(|(index, byte)| {
                if hyphenated && matches!(index, 8 | 13 | 18 | 23) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            })
        {
            Some(Self(raw.to_owned()))
        } else {
            None
        }
    }

    /// The validated representation of this cache partition.
    #[must_use]
    pub fn format(&self) -> ResponsesCacheFormat {
        if self.0.len() == 32 {
            ResponsesCacheFormat::Compact
        } else {
            ResponsesCacheFormat::Hyphenated
        }
    }

    /// The key to send on an opted-in request.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ResponsesCacheKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ResponsesCacheKey([redacted])")
    }
}

/// How configured providers present the registered tool catalog.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolDescriptions {
    /// Apply the protocol's usual description limits.
    #[default]
    Capped,
    /// Preserve descriptions and schemas for a catalog bounded by the host at admission.
    /// Dynamically selected tools keep the protocol's usual limits.
    Complete,
}

/// The controls one request carries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderOptions {
    /// Wire choices used only on the configured Responses route.
    pub responses: ResponsesPresentation,
    /// Optional cache partition, used only with an explicit opt-in.
    pub prompt_cache_key: Option<ResponsesCacheKey>,
    /// Provenance of standalone runtime status messages for the Responses route.
    pub statuses: trogonai_harness_types::context_projection::ProjectedStatuses,
    /// Detached historical function calls imported by a transcript hook.
    /// Only Responses may send these without a result for provider validation.
    pub imported_calls: Vec<trogonai_harness_types::ToolCallId>,
    /// Text projection only. The journal retains the actual tool status.
    pub tool_errors: ToolErrorPresentation,
    /// How much of the registered tool catalog a configured provider sees.
    pub tool_descriptions: ToolDescriptions,
    /// The effort level to ask for, when there is one worth asking for.
    ///
    /// A name or nothing says the same thing once.
    pub reasoning: Option<EffortName>,
    /// Whether to ask for the low-latency variant.
    pub fast: bool,
    /// Explicit premium latency preference, independent of Fast.
    pub service_tier: trogonai_harness_types::service_tier::ServiceTierPreference,
    /// Whether to let the model call tools in parallel, when the runtime has an opinion.
    pub parallel_tool_calls: Option<bool>,
    /// Whether to place cache points in the request.
    pub prompt_caching: bool,
    /// Which gateway providers may serve the request.
    pub routing: trogonai_harness_types::ProviderRouting,
}

/// What a provider is asked to negotiate beyond the conversation itself.
///
/// There is no separate build step here, so they group into one value that defaults to asking
/// for nothing, which is what makes adding a knob in a later phase a non-breaking change.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RequestOptions {
    /// Output ceiling, when the caller imposes one.
    pub max_output_tokens: Option<u32>,
    /// Whether images may be sent.
    pub vision: VisionMode,
    /// Schema the answer must satisfy, when the caller requires one.
    pub response_format: Option<StructuredResponseFormat>,
    /// How long the turn may take before the caller stops waiting.
    ///
    /// `BuildBudget` pairs an absolute deadline with a cancel flag. The flag is
    /// gone because dropping the stream cancels, and the deadline is a duration
    /// rather than an instant so that a request stays a value: an [`Instant`]
    /// captured here would start counting when the request was built rather than
    /// when it was sent, and it would not exist at all under `wasm32`.
    ///
    /// [`Instant`]: std::time::Instant
    pub deadline: Option<Duration>,
    /// Which layer retries a failed attempt.
    pub retries: AttemptOwner,
    /// The controls the resolved model exposes and this turn asks for.
    ///
    /// A turn that already carries its conversation carries the knobs it negotiated too, so the
    /// encoder cannot be handed one without the other.
    pub provider: ProviderOptions,
}

/// The image bytes one turn sends, resolved before it is encoded.
///
/// A message's entry stands for everything that message shows the model, so a prompt with an
/// entry sends exactly those images whether or not it also carries attachments. That is what
/// lets a turn assembled from nothing but bytes, such as an inspection of images the
/// conversation never named, go out through the same encoder as an ordinary prompt.
///
/// The bytes ride on the request because a provider is handed nothing else: a
/// turn that cannot carry its own images is one whose images cannot reach the
/// wire.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerifiedImages {
    by_message: BTreeMap<usize, Vec<VerifiedSnapshot>>,
}

impl VerifiedImages {
    /// A turn that sends no image bytes at all.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// A turn whose message at `message_index` sends `snapshots`.
    #[must_use]
    pub fn attached_to(message_index: usize, snapshots: Vec<VerifiedSnapshot>) -> Self {
        let mut images = Self::none();
        images.attach(message_index, snapshots);
        images
    }

    /// Says what the message at `message_index` sends, replacing anything said
    /// about it before.
    pub fn attach(&mut self, message_index: usize, snapshots: Vec<VerifiedSnapshot>) {
        self.by_message.insert(message_index, snapshots);
    }

    /// Whether any message sends image bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_message.values().all(Vec::is_empty)
    }

    /// What the message at `message_index` sends.
    #[must_use]
    pub fn for_message(&self, message_index: usize) -> &[VerifiedSnapshot] {
        self.by_message.get(&message_index).map_or(&[], Vec::as_slice)
    }

    /// The messages something was said about, in order.
    pub fn message_indexes(&self) -> impl Iterator<Item = usize> {
        self.by_message.keys().copied()
    }
}

/// The verified bytes behind image attachments, held by the attachment they
/// stand for rather than by where a message happens to sit.
///
/// A conversation is laid out again for every request, and the layout moves messages: a system
/// prompt goes in front, a projection drops a Vision call. [`Self::on`] is the same rule,
/// settled before encoding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerifiedAttachments {
    held: Vec<(ImageAttachment, VerifiedSnapshot)>,
}

impl VerifiedAttachments {
    /// No attachment has bytes.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// Records `snapshot` as what `attachment` shows, replacing anything
    /// recorded for it before.
    pub fn hold(&mut self, attachment: ImageAttachment, snapshot: VerifiedSnapshot) {
        match self.held.iter_mut().find(|(held, _)| *held == attachment) {
            Some(entry) => entry.1 = snapshot,
            None => self.held.push((attachment, snapshot)),
        }
    }

    /// Takes over everything `other` holds, its bytes winning for an
    /// attachment both hold.
    pub fn absorb(&mut self, other: Self) {
        for (attachment, snapshot) in other.held {
            self.hold(attachment, snapshot);
        }
    }

    /// Whether no attachment has bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// The bytes `attachment` shows, when they are held.
    #[must_use]
    pub fn for_attachment(&self, attachment: &ImageAttachment) -> Option<&VerifiedSnapshot> {
        self.held
            .iter()
            .find(|(held, _)| held == attachment)
            .map(|(_, snapshot)| snapshot)
    }

    /// Keeps only the attachments `keep` answers yes for.
    pub fn retain(&mut self, mut keep: impl FnMut(&ImageAttachment) -> bool) {
        self.held.retain(|(attachment, _)| keep(attachment));
    }

    /// The bytes each of `messages` sends, keyed to where it sits.
    ///
    /// A user message is given bytes only when every attachment it carries
    /// has them, so a message missing one is left for the encoder to refuse
    /// rather than sent showing fewer images than it names.
    #[must_use]
    pub fn on(&self, messages: &[Message]) -> VerifiedImages {
        let mut resolved = VerifiedImages::none();
        for (index, message) in messages.iter().enumerate() {
            let Message::User { images, .. } = message else {
                continue;
            };
            if images.is_empty() {
                continue;
            }
            let snapshots: Option<Vec<VerifiedSnapshot>> = images
                .iter()
                .map(|attachment| self.for_attachment(attachment).cloned())
                .collect();
            if let Some(snapshots) = snapshots {
                resolved.attach(index, snapshots);
            }
        }
        resolved
    }
}

/// A server-described tool whose schema is already JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicFunctionTool {
    /// Registered name.
    pub name: ToolName,
    /// One-line purpose, sent to the provider.
    pub description: String,
    /// JSON Schema for the arguments, already rendered.
    pub input_schema: serde_json::Value,
    /// Which catalog advertised it, when the runtime vouched for one.
    pub mcp_binding: Option<McpToolBinding>,
}

/// The tools one request advertises.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolSelection {
    /// Built-in tools the runtime registered.
    pub advertised: Vec<ToolSpec>,
    /// Extra schemas bundled beside the registry, when a route adds them.
    pub additional: Vec<ToolSpec>,
    /// MCP tools selected for this turn.
    pub selected_dynamic: Vec<DynamicFunctionTool>,
}

impl ToolSelection {
    /// The registered tool named `name`, if this selection advertises one.
    #[must_use]
    pub fn advertised_function(&self, name: &ToolName) -> Option<&ToolSpec> {
        self.advertised
            .iter()
            .find(|tool| tool.name == *name)
            .or_else(|| self.additional.iter().find(|tool| tool.name == *name))
    }
}

/// A provider prompt whose lanes were mixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid provider prompt")]
pub struct InvalidProviderPromptError;

/// Checks that instructions and conversation occupy separate lanes.
///
/// System instructions may carry only trusted text; the conversation must not repeat them as
/// messages.
///
/// # Errors
///
/// Returns [`InvalidProviderPromptError`] when either lane carries something it
/// should not.
pub fn validate_prompt_lanes(instructions: &[Message], messages: &[Message]) -> Result<(), InvalidProviderPromptError> {
    for instruction in instructions {
        if !instruction_is_trusted_system(instruction) {
            return Err(InvalidProviderPromptError);
        }
    }
    for message in messages {
        if message.role() == Role::System
            || matches!(message, Message::ContextNote { .. } | Message::ContextSnapshot { .. })
        {
            return Err(InvalidProviderPromptError);
        }
    }
    Ok(())
}

fn instruction_is_trusted_system(message: &Message) -> bool {
    matches!(
        message,
        Message::System { content, .. } if !content.is_empty()
    )
}

/// Hook the provider calls once after serialization succeeds and before delivery.
pub trait ProviderAdmission: Send + Sync {
    /// Marks the request as admitted.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderAdmissionError::Missing`] when no hook was supplied,
    /// and [`ProviderAdmissionError::Refused`] when the hook refuses.
    fn admit(&self) -> Result<(), ProviderAdmissionError>;
}

/// Why a provider could not admit a request.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderAdmissionError {
    /// No admission hook was supplied.
    #[error("provider admission missing")]
    Missing,
    /// The hook refused admission.
    #[error("{0}")]
    Refused(String),
}

/// Pure provider input used by serializers and permission reviewers.
#[derive(Debug, Clone)]
pub struct RequestData {
    /// Model to serve the turn.
    pub model: ModelId,
    /// Trusted instructions, kept apart from the conversation.
    pub instructions: Vec<Message>,
    /// Full conversation, oldest first, with no system messages.
    pub messages: Vec<Message>,
    /// Tools to advertise.
    pub tools: ToolSelection,
    /// Tool-calling constraint.
    pub tool_choice: ToolChoice,
    /// Everything the caller is willing to leave to the provider's defaults.
    pub options: RequestOptions,
    /// The image bytes the conversation sends, already verified.
    pub images: VerifiedImages,
}

impl RequestData {
    /// Checks that the instructions and conversation occupy separate lanes.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidProviderPromptError`] when either lane carries something it
    /// should not.
    pub fn validate_prompt(&self) -> Result<(), InvalidProviderPromptError> {
        validate_prompt_lanes(&self.instructions, &self.messages)
    }
}

/// One turn's worth of input to a provider.
#[derive(Debug, Clone)]
pub struct ProviderRequest {
    /// Model to serve the turn.
    pub model: ModelId,
    /// Full conversation, oldest first.
    pub messages: Vec<Message>,
    /// Tools to advertise.
    pub tools: Vec<ToolSpec>,
    /// MCP tools this turn selected, advertised beside [`Self::tools`].
    ///
    /// A selected tool is not a [`ToolSpec`]: its schema came from a server at runtime rather
    /// than from the registry, so it travels as already-rendered JSON and cannot be folded into
    /// the list above.
    pub selected_dynamic: Vec<DynamicFunctionTool>,
    /// Tool-calling constraint.
    pub tool_choice: ToolChoice,
    /// Everything the caller is willing to leave to the provider's defaults.
    pub options: RequestOptions,
    /// The image bytes the conversation sends, already verified.
    pub images: VerifiedImages,
}

/// Whether a request that failed in transit could already have reached the
/// provider.
///
/// Here it is a value carried on the failure that reports it, because nothing reads it before
/// the failure exists and nothing may read it after.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Delivery {
    /// The request never left; resending bills nothing twice.
    #[default]
    DefinitelyUnsent,
    /// The request may have been served, so resending may be billed twice.
    PossiblySent,
}

/// What interrupted a request in transit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkFailureCause {
    /// The connection failed, timed out, or dropped.
    TransportInterrupted,
    /// The machine slept and woke while the request was open.
    SystemResumed,
    /// The network path is provably down (refused, unreachable, DNS).
    ConnectivityLost,
    /// The stream produced no bytes past the stall threshold.
    StreamStalled,
}

/// What a transport failure proved about how far the request got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkFailure {
    /// What interrupted it.
    pub cause: NetworkFailureCause,
    /// How far it got before that.
    pub delivery: Delivery,
}

impl NetworkFailure {
    /// Whether resending this request cannot be billed twice.
    ///
    /// The cause is diagnosis and does not enter the decision: a request that
    /// never left is safe to resend however it was interrupted, and one that may
    /// have been served is not.
    #[must_use]
    pub const fn is_retry_safe(&self) -> bool {
        matches!(self.delivery, Delivery::DefinitelyUnsent)
    }
}

/// Something that went wrong producing a turn.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// Credentials are missing or rejected.
    #[error("authentication failed: {0}")]
    Unauthorized(String),
    /// The provider reported exhausted account quota.
    #[error("provider quota exhausted; check account billing and quota before retrying")]
    QuotaExhausted,
    /// The provider asked for a slower rate.
    #[error("rate limited")]
    RateLimited {
        /// How long to wait, when the provider said.
        retry_after: Option<Duration>,
    },
    /// The provider rejected the request as malformed.
    #[error("provider rejected the request: {0}")]
    BadRequest(String),
    /// The provider failed on its side.
    #[error("provider error (status {status}): {message}")]
    Upstream {
        /// HTTP status.
        status: u16,
        /// Body or summary.
        message: String,
    },
    /// The transport failed.
    ///
    /// Both describe the failure, so both are carried by it.
    #[error("transport failure: {message}")]
    Transport {
        /// Detail.
        message: String,
        /// What the attempt proved about how far it got.
        failure: NetworkFailure,
    },
    /// The request may already have been served and billed, and must not be
    /// sent again without being asked for again.
    #[error("the provider may already have processed this request, so it was not sent again: {0}")]
    OutcomeUnknown(String),
    /// The response did not parse.
    #[error("malformed provider response: {0}")]
    Malformed(String),
    /// The caller dropped the stream or asked to stop.
    #[error("cancelled")]
    Cancelled,
}

impl ProviderError {
    /// Classifies a structured HTTP upstream refusal without guessing from prose.
    #[must_use]
    pub fn from_upstream(status: u16, message: String) -> Self {
        if refuses_for_quota(status, &message) {
            Self::QuotaExhausted
        } else {
            Self::Upstream { status, message }
        }
    }

    /// A compatible upstream error body for transports without a quota variant.
    pub const QUOTA_EXHAUSTED_BODY: &str = r#"{"error":{"code":"insufficient_quota"}}"#;

    /// Exact code carried by the non-retryable `malformed` case in provider
    /// WIT 0.1.0. Older readers keep their conservative retry behavior.
    pub const WIT_OUTCOME_UNKNOWN: &str = "trogonai:provider/outcome-unknown@1";

    /// Escape a diagnostic starting with the reserved code, including one
    /// already escaped by an earlier hop. Never interpret provider prose.
    #[must_use]
    pub fn encode_wit_malformed(mut message: String) -> String {
        if message.starts_with(Self::WIT_OUTCOME_UNKNOWN) {
            message.insert_str(0, Self::WIT_OUTCOME_UNKNOWN);
        }
        message
    }

    /// Recover the delivery classification without passing host diagnostics
    /// to the guest or treating a substring match as an uncertain result.
    #[must_use]
    pub fn from_wit_malformed(mut message: String) -> Self {
        if message == Self::WIT_OUTCOME_UNKNOWN {
            return Self::OutcomeUnknown("provider delivery could not be confirmed".into());
        }
        if message
            .strip_prefix(Self::WIT_OUTCOME_UNKNOWN)
            .is_some_and(|rest| rest.starts_with(Self::WIT_OUTCOME_UNKNOWN))
        {
            message.drain(..Self::WIT_OUTCOME_UNKNOWN.len());
        }
        Self::Malformed(message)
    }

    /// Whether the agent may retry this attempt.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::RateLimited { .. } | Self::Upstream { .. } => true,
            Self::Transport { failure, .. } => failure.is_retry_safe(),
            Self::QuotaExhausted
            | Self::Unauthorized(_)
            | Self::BadRequest(_)
            | Self::OutcomeUnknown(_)
            | Self::Malformed(_)
            | Self::Cancelled => false,
        }
    }
}

/// Whether an HTTP refusal is a `429` whose body names quota, by the same
/// test [`names_quota_exhaustion`] applies to an error inside a stream.
#[must_use]
pub fn refuses_for_quota(status: u16, body: &str) -> bool {
    status == 429
        && serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .is_some_and(|value| value.as_object().is_some_and(names_quota_exhaustion))
}

/// Whether a provider error body says the account is out of credit or over a
/// spend cap rather than busy.
///
/// The body is the whole error a provider sent, as an HTTP refusal or as one
/// event inside a stream already open; both are judged by this one test, so a
/// spend cap ends the turn whichever way it arrives. The first explicit `code`
/// (or a `type` more specific than a wrapper's) decides, so nested words never
/// outrank it; Anthropic's `details.error_code` beside its generic
/// `rate_limit_error` is read on top of it.
#[must_use]
pub fn names_quota_exhaustion(body: &serde_json::Map<String, serde_json::Value>) -> bool {
    structured_error_code(body)
        .into_iter()
        .chain(error_objects(body).filter_map(detail_error_code))
        .any(|code| QUOTA_EXHAUSTED_CODES.contains(&code))
}

fn detail_error_code(error: &serde_json::Map<String, serde_json::Value>) -> Option<&str> {
    error.get("details")?.get("error_code")?.as_str()
}

/// The body and the error objects it wraps, outermost first.
fn error_objects(
    body: &serde_json::Map<String, serde_json::Value>,
) -> impl Iterator<Item = &serde_json::Map<String, serde_json::Value>> {
    std::iter::once(body).chain(["error", "providerError"].into_iter().flat_map(|key| {
        let error = body.get(key).and_then(serde_json::Value::as_object);
        let inner = error.and_then(|error| error.get("error")?.as_object());
        error.into_iter().chain(inner)
    }))
}

fn structured_error_code(body: &serde_json::Map<String, serde_json::Value>) -> Option<&str> {
    named_code(body.get("code"))
        .or_else(|| {
            ["error", "providerError"].into_iter().find_map(|key| {
                let error = body.get(key)?;
                error_object_code(error).or_else(|| error.get("error").and_then(error_object_code))
            })
        })
        // The body's own `type` comes last: on a wrapper event (`error`,
        // `response.failed`) it names the event, not the failure.
        .or_else(|| specific_type(body.get("type")))
}

fn error_object_code(value: &serde_json::Value) -> Option<&str> {
    named_code(value.get("code")).or_else(|| specific_type(value.get("type")))
}

/// A `code` that names the failure. An HTTP status echoed as a string
/// (`"429"`) names nothing, so the `type` beside it decides.
fn named_code(code: Option<&serde_json::Value>) -> Option<&str> {
    code.and_then(serde_json::Value::as_str)
        .filter(|code| !code.bytes().all(|byte| byte.is_ascii_digit()))
}

fn specific_type(kind: Option<&serde_json::Value>) -> Option<&str> {
    kind.and_then(serde_json::Value::as_str)
        .filter(|kind| !matches!(*kind, "error" | "AI_APICallError"))
}

/// An incremental update from a provider.
///
/// A caller that only wants text matches `Content` and ignores the rest, rather than passing
/// null for three of four function pointers.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// A chunk of user-visible response text.
    Content(String),
    /// A chunk of reasoning, when the model exposes it separately.
    Reasoning(String),
    /// The model began requesting a tool. Arrives before its arguments finish
    /// streaming, so a caller can show the call immediately.
    ToolCallStarted {
        /// Call identity.
        id: ToolCallId,
        /// Tool being called.
        name: ToolName,
    },
    /// A chunk of a tool call's serialized arguments.
    ToolArguments {
        /// Call the chunk belongs to.
        id: ToolCallId,
        /// Raw JSON fragment.
        chunk: String,
    },
    /// The turn ended. Always the final event of a successful stream.
    ///
    /// Boxed because this variant is the only large one and the stream is built
    /// of the small ones: a turn ends once and sends thousands of text chunks,
    /// which would otherwise each carry the width of a whole completion.
    Finished(Box<TurnOutcome>),
}

/// The settled result of a turn.
///
/// This is [`ProviderCompletion`] itself rather than a second record shaped like it. A parallel
/// struct here would mean those checks are reachable only after a conversion someone has to
/// remember to perform.
pub type TurnOutcome = ProviderCompletion;

/// A provider's event stream.
pub type EventStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>;

/// Something that can serve a model turn.
#[async_trait]
pub trait StreamProvider: Send + Sync {
    /// Immutable identity of the actual host-admitted callee; absent by default.
    fn host_binding(&self) -> Option<HostProviderBinding> {
        None
    }

    /// Starts a turn. Resolves once the provider accepts the request, leaving the
    /// events to arrive on the stream. Dropping the returned stream cancels.
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError>;

    /// Models this provider can serve, for `trogonai-agent status` and model selection.
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError>;

    /// Host-authoritative paid latency support for this exact model and routing.
    /// Undescribed hosts remain unknown and cannot admit a paid tier.
    async fn premium_latency_capability(
        &self,
        _model: &ModelId,
        _routing: &trogonai_harness_types::ProviderRouting,
    ) -> Result<trogonai_harness_types::service_tier::PremiumLatencyCapability, ProviderError> {
        Ok(trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown)
    }
}

pub use trogonai_harness_types::HostProviderBinding;

/// Pins the actual admitted provider and one immutable metadata snapshot.
#[derive(Clone)]
pub struct BoundHostProvider {
    provider: std::sync::Arc<dyn StreamProvider>,
    binding: HostProviderBinding,
}

impl BoundHostProvider {
    /// Captures only metadata declared by this actual, already wrapped provider.
    #[must_use]
    pub fn capture(provider: std::sync::Arc<dyn StreamProvider>) -> Option<Self> {
        let binding = provider.host_binding()?;
        Some(Self { provider, binding })
    }
    /// The original immutable registration identity.
    #[must_use]
    pub fn binding(&self) -> HostProviderBinding {
        self.binding
    }
    /// The same provider that supplied the captured identity.
    #[must_use]
    pub fn provider(&self) -> std::sync::Arc<dyn StreamProvider> {
        self.provider.clone()
    }
}

#[cfg(test)]
mod tests;
