//! What a client can be asked for, and on which wire the asking happens.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::number::{self, Number, NumberError};
use crate::pattern::{self, PatternError};
use crate::uri;

mod constants;
pub use constants::LEGACY_URL_REQUIRED_ERROR_CODE;
use constants::{SERIALIZE_CANNOT_FAIL, TEXT_SERIALIZE_CANNOT_FAIL};

/// The protocol revision an elicitation request travelled on.
///
/// The wire is not a cosmetic detail: the same request is shaped differently
/// on each of them, and a response is only trustworthy on the wire it was
/// negotiated for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Wire {
    /// The current MCP revision.
    ModernMcp,
    /// MCP as of `2025-06-18`.
    LegacyMcp202506,
    /// MCP as of `2025-11-25`.
    LegacyMcp202511,
    /// The Agent Client Protocol.
    Acp,
}

impl Wire {
    /// Reports whether this is one of the superseded MCP revisions.
    #[must_use]
    pub const fn is_legacy(self) -> bool {
        matches!(self, Self::LegacyMcp202506 | Self::LegacyMcp202511)
    }
}

/// How a client is being asked to answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Fill in a form described by a schema.
    Form,
    /// Visit a URL and come back when it is done.
    Url,
    /// Something the request named that this build does not implement.
    Unknown,
}

impl Mode {
    /// The name this mode carries on the wire.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Form => "form",
            Self::Url => "url",
            Self::Unknown => "unknown",
        }
    }
}

/// How much a hostname should be trusted at a glance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HostClassification {
    /// Plain ASCII with no encoded labels.
    Ordinary,
    /// Carries at least one punycode label, so what is displayed and what is
    /// resolved may not be the same name.
    Punycode,
    /// Carries bytes outside ASCII.
    NonAscii,
}

/// Judges a hostname on its text alone.
///
/// Deliberately conservative and deliberately offline: a punycode label or any
/// non-ASCII byte earns a warning without anybody resolving the name, because
/// the question being answered is whether the name a person is about to read
/// can be read to mean something other than where they are going.
#[must_use]
pub fn classify_host(host: &str) -> HostClassification {
    for label in host.split('.') {
        let bytes = label.as_bytes();
        if bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"xn--") {
            return HostClassification::Punycode;
        }
    }
    if host.bytes().any(|byte| byte >= 0x80) {
        return HostClassification::NonAscii;
    }
    HostClassification::Ordinary
}

/// The elicitation modes a peer said it can handle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Capabilities {
    /// The peer can render a form from a schema.
    pub form: bool,
    /// The peer can send somebody to a URL.
    pub url: bool,
}

impl Capabilities {
    /// Reports whether this peer can handle `mode`.
    ///
    /// An unknown mode is never supported, whatever else the peer claimed.
    #[must_use]
    pub const fn supports(self, mode: Mode) -> bool {
        match mode {
            Mode::Form => self.form,
            Mode::Url => self.url,
            Mode::Unknown => false,
        }
    }

    /// Keeps only the modes both sides can handle.
    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        Self {
            form: self.form && other.form,
            url: self.url && other.url,
        }
    }

    /// Reports whether any mode at all is available.
    #[must_use]
    pub const fn any(self) -> bool {
        self.form || self.url
    }
}

/// Reads elicitation capabilities the way ACP defines them.
///
/// ACP deliberately has no empty-object fallback. A mode is supported only
/// when its property is present and is not JSON null.
#[must_use]
pub fn parse_acp_capabilities(client_capabilities: &Value) -> Capabilities {
    let Some(elicitation) = elicitation_capability(client_capabilities) else {
        return Capabilities::default();
    };
    declared_modes(elicitation)
}

/// Reads elicitation capabilities the way modern MCP defines them.
///
/// Modern MCP keeps its compatibility rule: an empty elicitation capability
/// means form mode. Once the object names anything at all, every mode goes
/// back to presence-and-not-null like ACP's.
#[must_use]
pub fn parse_modern_mcp_capabilities(client_capabilities: &Value) -> Capabilities {
    let Some(elicitation) = elicitation_capability(client_capabilities) else {
        return Capabilities::default();
    };
    if elicitation.is_empty() {
        return Capabilities { form: true, url: false };
    }
    declared_modes(elicitation)
}

fn elicitation_capability(client_capabilities: &Value) -> Option<&serde_json::Map<String, Value>> {
    client_capabilities.as_object()?.get("elicitation")?.as_object()
}

fn declared_modes(elicitation: &serde_json::Map<String, Value>) -> Capabilities {
    Capabilities {
        form: declared(elicitation, "form"),
        url: declared(elicitation, "url"),
    }
}

fn declared(elicitation: &serde_json::Map<String, Value>, mode: &str) -> bool {
    elicitation.get(mode).is_some_and(|value| !value.is_null())
}

/// The bounds every elicitation is parsed and validated within.
///
/// Held as one struct rather than constants so a caller can tighten them for a
/// server it trusts less, and so the numbers a request was judged against
/// travel with the judging.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Limits {
    /// The whole request.
    pub max_request_bytes: usize,
    /// The whole response.
    pub max_response_bytes: usize,
    /// The message shown to the person.
    pub max_message_bytes: usize,
    /// The requested schema.
    pub max_schema_bytes: usize,
    /// How many fields one form may have.
    pub max_fields: usize,
    /// How many options one field may offer.
    pub max_options: usize,
    /// One field name.
    pub max_name_bytes: usize,
    /// One label shown to the person.
    pub max_label_bytes: usize,
    /// One string value.
    pub max_string_bytes: usize,
    /// One pattern's source.
    pub max_pattern_bytes: usize,
    /// How deep a pattern may nest.
    pub max_pattern_depth: usize,
    /// How many states a compiled pattern may have.
    pub max_pattern_states: usize,
    /// How many times a pattern may repeat.
    pub max_pattern_repeat: usize,
    /// How many steps matching a pattern may take.
    pub max_pattern_steps: usize,
    /// One elicitation identifier.
    pub max_elicitation_id_bytes: usize,
    /// One number's source text.
    pub max_number_bytes: usize,
    /// How large a number's exponent may be.
    pub max_number_exponent_abs: i64,
    /// How many digits a number may expand to.
    pub max_number_expanded_digits: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_request_bytes: 128 * 1024,
            max_response_bytes: 128 * 1024,
            max_message_bytes: 8 * 1024,
            max_schema_bytes: 128 * 1024,
            max_fields: 64,
            max_options: 64,
            max_name_bytes: 256,
            max_label_bytes: 1024,
            max_string_bytes: 64 * 1024,
            max_pattern_bytes: 512,
            max_pattern_depth: 64,
            max_pattern_states: 2048,
            max_pattern_repeat: 1024,
            max_pattern_steps: 100_000,
            max_elicitation_id_bytes: 256,
            max_number_bytes: 4096,
            max_number_exponent_abs: 1_000_000,
            max_number_expanded_digits: 8192,
        }
    }
}

/// Why an elicitation was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Error {
    /// The request itself was not well-formed.
    #[error("the elicitation request is not well-formed")]
    InvalidRequest,
    /// The requested schema was not well-formed.
    #[error("the requested schema is not well-formed")]
    InvalidSchema,
    /// The requested schema asks for something this client will not render.
    #[error("the requested schema is not supported")]
    UnsupportedSchema,
    /// A field would collect a secret, which elicitation never does.
    #[error("the requested schema asks for a secret")]
    SecretField,
    /// The URL was not well-formed.
    #[error("the elicitation url is not well-formed")]
    InvalidUrl,
    /// The URL was not one this client will open.
    #[error("the elicitation url is not secure")]
    InsecureUrl,
    /// The response did not satisfy the schema it answers.
    #[error("the elicitation response does not satisfy its schema")]
    InvalidResponse,
    /// Something exceeded one of the [`Limits`].
    #[error("the elicitation exceeds its limits")]
    LimitExceeded,
    /// The request asked for a mode this client does not offer.
    #[error("the elicitation mode is not supported")]
    UnsupportedMode,
    /// The response named an action that is not one of the three.
    #[error("the elicitation action is not supported")]
    UnsupportedAction,
}

/// Which JSON-RPC id an ACP elicitation belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AcpRequestId<'request> {
    /// A numeric id.
    Integer(i64),
    /// A string id.
    String(&'request str),
}

/// The call an elicitation was raised from the middle of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operation<'request> {
    /// A `tools/call`, by tool name.
    ToolsCall(&'request str),
    /// A `resources/read`, by URI.
    ResourcesRead(&'request str),
    /// A `prompts/get`, by prompt name.
    PromptsGet(&'request str),
}

/// What an elicitation belongs to, and therefore what an answer must match.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope<'request> {
    /// One MCP operation.
    Operation(Operation<'request>),
    /// One ACP session, optionally one tool call within it.
    AcpSession {
        /// The session the elicitation was raised in.
        session_id: &'request str,
        /// The tool call within it, when there is one.
        tool_call_id: Option<&'request str>,
    },
    /// One ACP request, by its JSON-RPC id.
    AcpRequest(AcpRequestId<'request>),
}

/// Everything an answer has to match to be the answer to this request.
///
/// The generations are separate counters rather than one because they move
/// independently: a reconnect, a re-authentication and a catalog refresh each
/// invalidate a pending question for a different reason, and an answer that
/// arrives after any of them is answering a question nobody asked any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Binding<'request> {
    /// The server that asked.
    pub server_name: &'request str,
    /// What the question belongs to.
    pub scope: Scope<'request>,
    /// The runtime that owned the connection.
    pub runtime_generation: u64,
    /// The connection the question was asked over.
    pub connection_generation: u64,
    /// The client that asked.
    pub client_generation: u64,
    /// The catalog the question was asked against.
    pub catalog_generation: u64,
    /// The request within the connection.
    pub request_generation: u64,
    /// The credentials in force when it was asked.
    pub auth_generation: u64,
    /// Who was being asked, when anybody was.
    pub user_identity: Option<&'request str>,
    /// When the question stops being answerable.
    pub deadline_ms: i64,
}

/// What an answer claims about the question it is answering.
///
/// The same fields as [`Binding`] without the deadline, because the deadline is
/// the asker's to know and not the answerer's to claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AnswerBinding<'answer> {
    /// The server it claims to answer.
    pub server_name: &'answer str,
    /// The scope it claims to answer.
    pub scope: Scope<'answer>,
    /// The runtime it claims to have been asked by.
    pub runtime_generation: u64,
    /// The connection it claims to have been asked over.
    pub connection_generation: u64,
    /// The client it claims to have been asked by.
    pub client_generation: u64,
    /// The catalog it claims to have been asked against.
    pub catalog_generation: u64,
    /// The request it claims to answer.
    pub request_generation: u64,
    /// The credentials it claims were in force.
    pub auth_generation: u64,
    /// Who it claims to be from.
    pub user_identity: Option<&'answer str>,
}

/// Where a pending question has got to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RequestState {
    /// Asked, unanswered.
    #[default]
    Pending,
    /// Already answered once.
    Consumed,
    /// Withdrawn by whoever asked.
    Cancelled,
    /// The runtime that asked is gone.
    Retired,
}

/// Why an answer was not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rejection {
    /// The question was already answered.
    Duplicate,
    /// The deadline had passed.
    Late,
    /// The server that asked is no longer configured.
    RemovedServer,
    /// It answers a different server.
    WrongServer,
    /// It answers a different operation, session or request.
    WrongScope,
    /// A different runtime asked.
    WrongRuntime,
    /// A different connection asked.
    WrongConnection,
    /// A different client asked.
    WrongClientGeneration,
    /// The catalog moved on.
    WrongCatalogGeneration,
    /// It answers a different request.
    WrongRequestGeneration,
    /// The credentials changed underneath it.
    ChangedAuth,
    /// Somebody else answered.
    WrongUser,
    /// The question was withdrawn.
    Cancelled,
}

/// What to do with an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Transition {
    /// Take it, exactly once.
    Consume,
    /// Refuse it, for this reason.
    Reject(Rejection),
}

/// Decides whether an answer may be taken, without taking it.
///
/// Pure on purpose: whoever owns the state performs the mutation only after
/// this returns [`Transition::Consume`], while holding its own short-lived
/// lock. Keeping the decision out of the lock is what makes "exactly once"
/// checkable in isolation.
#[must_use]
pub fn decide_transition(
    state: RequestState,
    expected: &Binding<'_>,
    answer: &AnswerBinding<'_>,
    now_ms: i64,
    server_present: bool,
) -> Transition {
    if matches!(state, RequestState::Consumed) {
        return Transition::Reject(Rejection::Duplicate);
    }
    if matches!(state, RequestState::Cancelled | RequestState::Retired) {
        return Transition::Reject(Rejection::Cancelled);
    }
    if now_ms > expected.deadline_ms {
        return Transition::Reject(Rejection::Late);
    }
    if !server_present {
        return Transition::Reject(Rejection::RemovedServer);
    }
    if expected.server_name != answer.server_name {
        return Transition::Reject(Rejection::WrongServer);
    }
    if expected.scope != answer.scope {
        return Transition::Reject(Rejection::WrongScope);
    }
    if expected.runtime_generation != answer.runtime_generation {
        return Transition::Reject(Rejection::WrongRuntime);
    }
    if expected.connection_generation != answer.connection_generation {
        return Transition::Reject(Rejection::WrongConnection);
    }
    if expected.client_generation != answer.client_generation {
        return Transition::Reject(Rejection::WrongClientGeneration);
    }
    if expected.catalog_generation != answer.catalog_generation {
        return Transition::Reject(Rejection::WrongCatalogGeneration);
    }
    if expected.request_generation != answer.request_generation {
        return Transition::Reject(Rejection::WrongRequestGeneration);
    }
    if expected.auth_generation != answer.auth_generation {
        return Transition::Reject(Rejection::ChangedAuth);
    }
    if expected.user_identity != answer.user_identity {
        return Transition::Reject(Rejection::WrongUser);
    }
    Transition::Consume
}

/// What the person did with the question.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Action {
    /// Answered it.
    Accept,
    /// Refused to answer it.
    Decline,
    /// Withdrew from the whole operation.
    Cancel,
    /// Something else, which is never treated as any of the three.
    #[default]
    Unknown,
}

impl Action {
    /// The wire label for this action.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Decline => "decline",
            Self::Cancel => "cancel",
            Self::Unknown => "unknown",
        }
    }
}

/// Reads the action out of a response.
///
/// Anything that is not exactly one of the three known strings is
/// [`Action::Unknown`], never a default: a response nobody can read is not a
/// response to act on.
#[must_use]
pub fn parse_action(value: &Value) -> Action {
    match value.as_str() {
        Some("accept") => Action::Accept,
        Some("decline") => Action::Decline,
        Some("cancel") => Action::Cancel,
        _ => Action::Unknown,
    }
}

/// One elicitation, parsed and owned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The protocol it arrived over.
    pub wire: Wire,
    /// What it asks for.
    pub mode: Mode,
    /// The message shown to the person.
    pub message: String,
    /// The params exactly as they arrived, for anything that has to echo them.
    pub raw_params_json: String,
    /// The requested schema, for a form.
    pub requested_schema_json: Option<String>,
    /// The URL, for a url request.
    pub url: Option<String>,
    /// The URL's host, kept apart because it is what a person is warned about.
    pub url_host: Option<String>,
    /// The identifier a legacy completion notification will name.
    pub elicitation_id: Option<String>,
}

/// A legacy server saying one URL elicitation finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LegacyUrlCompletionNotification<'notification> {
    /// The elicitation it says finished.
    pub elicitation_id: &'notification str,
}

/// Reads a legacy URL completion notification, or refuses the whole envelope.
///
/// Every part is checked, not just the identifier: a notification that is not
/// JSON-RPC 2.0, not this method, or carries an identifier outside its bound is
/// not a notification about anything the runtime is waiting for.
#[must_use]
pub fn classify_legacy_url_completion_notification<'notification>(
    value: &'notification Value,
    limits: &Limits,
) -> Option<LegacyUrlCompletionNotification<'notification>> {
    let envelope = value.as_object()?;
    if envelope.get("jsonrpc")?.as_str()? != "2.0" {
        return None;
    }
    if envelope.get("method")?.as_str()? != "notifications/elicitation/complete" {
        return None;
    }
    let elicitation_id = envelope.get("params")?.as_object()?.get("elicitationId")?.as_str()?;
    if elicitation_id.is_empty() || elicitation_id.len() > limits.max_elicitation_id_bytes {
        return None;
    }
    Some(LegacyUrlCompletionNotification { elicitation_id })
}

/// The URL elicitations one legacy error asked to have opened.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UrlRequired {
    /// The requests, in the order the server listed them.
    pub requests: Vec<Request>,
}

/// What a legacy completion notification claims about where it came from.
///
/// It carries no request generation and no scope of its own: a notification
/// belongs to the whole waiting group, so those are taken from what was
/// expected rather than from what arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LegacyUrlCompletionIdentity<'notification> {
    /// The server it claims to be from.
    pub server_name: &'notification str,
    /// The elicitation it says finished.
    pub elicitation_id: &'notification str,
    /// The runtime it claims asked.
    pub runtime_generation: u64,
    /// The connection it claims to have arrived over.
    pub connection_generation: u64,
    /// The client it claims asked.
    pub client_generation: u64,
    /// The catalog it claims to have been asked against.
    pub catalog_generation: u64,
    /// The credentials it claims were in force.
    pub auth_generation: u64,
}

/// Why a legacy completion notification was not recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LegacyUrlCompletionRejection {
    /// It named an elicitation nobody is waiting on.
    UnknownId,
    /// That one already finished.
    Duplicate,
    /// It does not belong to the group that is waiting.
    Binding(Rejection),
}

/// What to do with a legacy completion notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LegacyUrlCompletionTransition {
    /// Mark this one finished.
    Record {
        /// Which of the waiting elicitations it was.
        index: usize,
        /// Nothing else in the group is still waiting.
        all_complete: bool,
    },
    /// Refuse it, for this reason.
    Reject(LegacyUrlCompletionRejection),
}

/// Correlates one legacy URL completion notification against what is waiting.
///
/// Pure, like [`decide_transition`]: whoever owns the waiters applies
/// [`LegacyUrlCompletionTransition::Record`] under its own short-lived lock.
///
/// # Panics
///
/// In debug builds, if `ids` and `completed` describe different numbers of
/// elicitations.
#[must_use]
pub fn decide_legacy_url_completion(
    expected: &Binding<'_>,
    ids: &[&str],
    completed: &[bool],
    notification: &LegacyUrlCompletionIdentity<'_>,
    now_ms: i64,
    server_present: bool,
) -> LegacyUrlCompletionTransition {
    debug_assert_eq!(ids.len(), completed.len());

    let binding_transition = decide_transition(
        RequestState::Pending,
        expected,
        &AnswerBinding {
            server_name: notification.server_name,
            scope: expected.scope,
            runtime_generation: notification.runtime_generation,
            connection_generation: notification.connection_generation,
            client_generation: notification.client_generation,
            catalog_generation: notification.catalog_generation,
            request_generation: expected.request_generation,
            auth_generation: notification.auth_generation,
            user_identity: expected.user_identity,
        },
        now_ms,
        server_present,
    );
    if let Transition::Reject(reason) = binding_transition {
        return LegacyUrlCompletionTransition::Reject(LegacyUrlCompletionRejection::Binding(reason));
    }

    for (index, id) in ids.iter().enumerate() {
        if *id != notification.elicitation_id {
            continue;
        }
        if completed[index] {
            return LegacyUrlCompletionTransition::Reject(LegacyUrlCompletionRejection::Duplicate);
        }
        let remaining = completed
            .iter()
            .enumerate()
            .filter(|&(other_index, is_complete)| other_index != index && !*is_complete)
            .count();
        return LegacyUrlCompletionTransition::Record {
            index,
            all_complete: remaining == 0,
        };
    }
    LegacyUrlCompletionTransition::Reject(LegacyUrlCompletionRejection::UnknownId)
}

/// What the person said about opening the URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LegacyUrlConsent {
    /// Go ahead.
    Accepted,
    /// No.
    Declined,
    /// Abandon the whole operation.
    Cancelled,
}

/// How the runtime can find out that the URL was dealt with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LegacyUrlCompletionProof {
    /// It cannot: the server sends no completion notification.
    #[default]
    None,
    /// The server sends one.
    Notifications,
    /// The person says so by asking again.
    ManualRetry,
}

/// What to do after asking about a legacy URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LegacyUrlRetryDecision {
    /// Wait to be told it finished.
    AwaitCompletion,
    /// Send the call again now.
    Retry,
    /// The person said no.
    Declined,
    /// The person abandoned the operation.
    Cancelled,
}

/// Decides what happens after the person answers a legacy URL request.
///
/// Consent decides first: a person who declined is not retried at because the
/// server happens to offer notifications.
#[must_use]
pub const fn decide_legacy_url_retry(
    consent: LegacyUrlConsent,
    proof: LegacyUrlCompletionProof,
) -> LegacyUrlRetryDecision {
    match consent {
        LegacyUrlConsent::Declined => LegacyUrlRetryDecision::Declined,
        LegacyUrlConsent::Cancelled => LegacyUrlRetryDecision::Cancelled,
        LegacyUrlConsent::Accepted => match proof {
            LegacyUrlCompletionProof::None => LegacyUrlRetryDecision::AwaitCompletion,
            LegacyUrlCompletionProof::Notifications | LegacyUrlCompletionProof::ManualRetry => {
                LegacyUrlRetryDecision::Retry
            }
        },
    }
}

/// Renders the URL elicitations a legacy error asked for, keyed by identifier.
///
/// The params are written through exactly as they arrived. Anything the server
/// sent that runtime does not understand still has to reach whoever renders the
/// request, and re-encoding a value the runtime only half understands is how a request
/// stops meaning what the server said.
///
/// # Errors
///
/// [`Error::LimitExceeded`] once the rendered object passes
/// [`Limits::max_response_bytes`], and [`Error::InvalidRequest`] for a request
/// carrying no identifier to key it by.
pub fn render_legacy_url_required_requests(required: &UrlRequired, limits: &Limits) -> Result<String, Error> {
    let mut out = String::from("{");
    for (index, request) in required.requests.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let Some(elicitation_id) = request.elicitation_id.as_deref() else {
            return Err(Error::InvalidRequest);
        };
        let Ok(key) = serde_json::to_string(elicitation_id) else {
            return Err(Error::InvalidRequest);
        };
        out.push_str(&key);
        out.push_str(":{\"method\":\"elicitation/create\",\"params\":");
        out.push_str(&request.raw_params_json);
        out.push('}');
        if out.len() > limits.max_response_bytes {
            return Err(Error::LimitExceeded);
        }
    }
    out.push('}');
    Ok(out)
}

/// What a form field asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FieldKind {
    /// Free text.
    #[default]
    String,
    /// Any JSON number.
    Number,
    /// A JSON number with nothing after the decimal point.
    Integer,
    /// True or false.
    Boolean,
    /// Exactly one of a fixed set.
    SingleSelect,
    /// Any number of a fixed set, each at most once.
    MultiSelect,
}

/// The `format` keyword, once it has been recognized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Format {
    /// No `format` was named.
    #[default]
    None,
    /// `email`.
    Email,
    /// `uri`.
    Uri,
    /// `date`.
    Date,
    /// `date-time`.
    DateTime,
    /// A `format` this build does not check.
    Unknown,
}

/// One option of a select field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// What is sent back when this option is picked.
    pub value: String,
    /// What is shown for it.
    pub title: String,
    /// Longer text about it, which only ACP is allowed to supply.
    pub description: Option<String>,
}

/// One field of a form, with every constraint the schema placed on it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Field {
    /// The property name, which is also the key in the answer.
    pub name: String,
    /// What is shown instead of the name, when the schema supplied one.
    pub title: Option<String>,
    /// Longer text about the field.
    pub description: Option<String>,
    /// What the field asks for.
    pub kind: FieldKind,
    /// Whether an answer must include it.
    pub required: bool,
    /// The `default`, kept as the JSON it was written as.
    pub default_json: Option<String>,
    /// `minLength`, in codepoints.
    pub min_length: Option<usize>,
    /// `maxLength`, in codepoints.
    pub max_length: Option<usize>,
    /// `minimum`.
    pub minimum: Option<Number>,
    /// `maximum`.
    pub maximum: Option<Number>,
    /// `multipleOf`.
    pub multiple_of: Option<Number>,
    /// `minItems`.
    pub min_items: Option<usize>,
    /// `maxItems`.
    pub max_items: Option<usize>,
    /// The recognized `format`.
    pub format: Format,
    /// The `format` exactly as it was written, including one nobody checks.
    pub format_name: Option<String>,
    /// The `pattern`, already validated as one this engine can run.
    pub pattern: Option<String>,
    /// The options of a select field.
    pub choices: Vec<Choice>,
}

impl Field {
    /// What to show for this field: its title when it has one, its name
    /// otherwise.
    #[must_use]
    pub fn display_name(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }
}

/// A form, as much of one as this build is willing to render.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FormSchema {
    /// The form's title.
    pub title: Option<String>,
    /// The form's description.
    pub description: Option<String>,
    /// The fields, in the order the schema listed its properties.
    pub fields: Vec<Field>,
}

/// Reads a form out of a `requestedSchema` document.
///
/// # Errors
///
/// [`Error::LimitExceeded`] when the document or anything in it is past
/// `limits`, [`Error::InvalidSchema`] when it is not a form, and
/// [`Error::UnsupportedSchema`] for a form this build refuses to render at all.
pub fn parse_form_schema(wire: Wire, schema_json: &str, limits: &Limits) -> Result<FormSchema, Error> {
    if schema_json.len() > limits.max_schema_bytes {
        return Err(Error::LimitExceeded);
    }
    let schema: Value = serde_json::from_str(schema_json).map_err(|_| Error::InvalidSchema)?;
    parse_form_schema_value(wire, &schema, limits)
}

fn parse_form_schema_value(wire: Wire, schema: &Value, limits: &Limits) -> Result<FormSchema, Error> {
    let Some(object) = schema.as_object() else {
        return Err(Error::InvalidSchema);
    };
    if wire == Wire::Acp
        && (contains_key_recursive(schema, "$schema", schema_node_limit(limits))
            || contains_key_recursive(schema, "enumNames", schema_node_limit(limits)))
    {
        return Err(Error::UnsupportedSchema);
    }
    if wire != Wire::Acp && (object.contains_key("title") || object.contains_key("description")) {
        return Err(Error::UnsupportedSchema);
    }
    if let Some(additional) = object.get("additionalProperties")
        && additional.as_bool() != Some(false)
    {
        return Err(Error::UnsupportedSchema);
    }
    if object.get("type").and_then(Value::as_str) != Some("object") {
        return Err(Error::InvalidSchema);
    }
    let Some(properties) = object.get("properties") else {
        return Err(Error::InvalidSchema);
    };
    let Some(properties) = properties.as_object() else {
        return Err(Error::LimitExceeded);
    };
    if properties.len() > limits.max_fields {
        return Err(Error::LimitExceeded);
    }

    let mut required_names: HashSet<&str> = HashSet::new();
    if let Some(required) = object.get("required") {
        let Some(items) = required.as_array() else {
            return Err(Error::InvalidSchema);
        };
        if items.len() > limits.max_fields {
            return Err(Error::InvalidSchema);
        }
        for name in items {
            let Some(name) = name.as_str() else {
                return Err(Error::InvalidSchema);
            };
            if name.is_empty()
                || name.len() > limits.max_name_bytes
                || !properties.contains_key(name)
                || !required_names.insert(name)
            {
                return Err(Error::InvalidSchema);
            }
        }
    }

    let mut fields = Vec::with_capacity(properties.len());
    for (name, property) in properties {
        if name.is_empty() || name.len() > limits.max_name_bytes {
            return Err(Error::InvalidSchema);
        }
        fields.push(parse_field(
            wire,
            name,
            property,
            required_names.contains(name.as_str()),
            limits,
        )?);
    }

    let mut form = FormSchema {
        fields,
        ..FormSchema::default()
    };
    if let Some(title) = object.get("title") {
        form.title = Some(copy_string(title, limits.max_label_bytes, Error::InvalidSchema)?);
    }
    if let Some(description) = object.get("description") {
        form.description = Some(copy_string(description, limits.max_label_bytes, Error::InvalidSchema)?);
    }
    Ok(form)
}

fn schema_node_limit(limits: &Limits) -> usize {
    limits.max_fields.saturating_mul(limits.max_options)
}

fn parse_field(wire: Wire, name: &str, schema: &Value, required: bool, limits: &Limits) -> Result<Field, Error> {
    let Some(object) = schema.as_object() else {
        return Err(Error::InvalidSchema);
    };
    if wire == Wire::Acp && object.contains_key("enumNames") {
        return Err(Error::UnsupportedSchema);
    }
    let Some(type_value) = object.get("type") else {
        return Err(Error::InvalidSchema);
    };
    let Some(type_name) = type_value.as_str() else {
        return Err(Error::UnsupportedSchema);
    };

    let mut field = Field {
        name: name.to_owned(),
        required,
        ..Field::default()
    };
    if let Some(title) = object.get("title") {
        field.title = Some(copy_string(title, limits.max_label_bytes, Error::InvalidSchema)?);
    }
    if let Some(description) = object.get("description") {
        field.description = Some(copy_string(description, limits.max_label_bytes, Error::InvalidSchema)?);
    }
    if is_secret_field(&field.name, field.title.as_deref()) {
        return Err(Error::SecretField);
    }

    match type_name {
        "string" => {
            field.kind = FieldKind::String;
            parse_string_constraints(&mut field, object, limits, wire)?;
            if let Some(choices) = object.get("oneOf") {
                if wire == Wire::LegacyMcp202506 {
                    return Err(Error::UnsupportedSchema);
                }
                field.choices = parse_titled_choices(choices, limits, wire == Wire::Acp)?;
                field.kind = FieldKind::SingleSelect;
            } else if let Some(choices) = object.get("enum") {
                field.choices = parse_enum_choices(choices, object.get("enumNames"), limits, wire)?;
                field.kind = FieldKind::SingleSelect;
            }
        }
        "number" => {
            field.kind = FieldKind::Number;
            parse_number_constraints(&mut field, object, limits)?;
        }
        "integer" => {
            field.kind = FieldKind::Integer;
            parse_number_constraints(&mut field, object, limits)?;
        }
        "boolean" => field.kind = FieldKind::Boolean,
        "array" => {
            if wire == Wire::LegacyMcp202506 {
                return Err(Error::UnsupportedSchema);
            }
            field.kind = FieldKind::MultiSelect;
            parse_multi_select(&mut field, object, limits, wire)?;
        }
        _ => return Err(Error::UnsupportedSchema),
    }

    if let Some(default_value) = object.get("default") {
        field.default_json = Some(stringify_bounded(default_value, limits.max_string_bytes)?);
        validate_field_value(&field, default_value, limits)?;
    }
    Ok(field)
}

fn parse_string_constraints(
    field: &mut Field,
    object: &Map<String, Value>,
    limits: &Limits,
    wire: Wire,
) -> Result<(), Error> {
    field.min_length = optional_usize(object, "minLength", limits.max_string_bytes)?;
    field.max_length = optional_usize(object, "maxLength", limits.max_string_bytes)?;
    if let (Some(minimum), Some(maximum)) = (field.min_length, field.max_length)
        && minimum > maximum
    {
        return Err(Error::InvalidSchema);
    }
    if let Some(format_value) = object.get("format") {
        let format_name = copy_string(format_value, limits.max_name_bytes, Error::InvalidSchema)?;
        field.format = classify_format(&format_name);
        field.format_name = Some(format_name);
        if field.format == Format::Unknown && wire != Wire::Acp {
            return Err(Error::UnsupportedSchema);
        }
    }
    if let Some(pattern_value) = object.get("pattern") {
        if wire == Wire::LegacyMcp202506 {
            return Err(Error::UnsupportedSchema);
        }
        let Some(pattern) = pattern_value.as_str() else {
            return Err(Error::LimitExceeded);
        };
        if pattern.len() > limits.max_pattern_bytes {
            return Err(Error::LimitExceeded);
        }
        validate_pattern(pattern, limits)?;
        field.pattern = Some(pattern.to_owned());
    }
    Ok(())
}

fn parse_number_constraints(field: &mut Field, object: &Map<String, Value>, limits: &Limits) -> Result<(), Error> {
    field.minimum = optional_exact_number(object, "minimum", limits)?;
    field.maximum = optional_exact_number(object, "maximum", limits)?;
    field.multiple_of = optional_exact_number(object, "multipleOf", limits)?;
    if let (Some(minimum), Some(maximum)) = (field.minimum.as_ref(), field.maximum.as_ref())
        && minimum > maximum
    {
        return Err(Error::InvalidSchema);
    }
    if let Some(multiple) = field.multiple_of.as_ref()
        && (multiple.is_negative() || multiple.is_zero())
    {
        return Err(Error::InvalidSchema);
    }
    Ok(())
}

fn parse_multi_select(
    field: &mut Field,
    object: &Map<String, Value>,
    limits: &Limits,
    wire: Wire,
) -> Result<(), Error> {
    field.min_items = optional_usize(object, "minItems", limits.max_options)?;
    field.max_items = optional_usize(object, "maxItems", limits.max_options)?;
    if let (Some(minimum), Some(maximum)) = (field.min_items, field.max_items)
        && minimum > maximum
    {
        return Err(Error::InvalidSchema);
    }
    let Some(items) = object.get("items").and_then(Value::as_object) else {
        return Err(Error::InvalidSchema);
    };
    if let Some(choices) = items.get("anyOf") {
        if let Some(item_type) = items.get("type")
            && item_type.as_str() != Some("string")
        {
            return Err(Error::UnsupportedSchema);
        }
        field.choices = parse_titled_choices(choices, limits, wire == Wire::Acp)?;
    } else if let Some(choices) = items.get("enum") {
        let Some(item_type) = items.get("type") else {
            return Err(Error::InvalidSchema);
        };
        if item_type.as_str() != Some("string") {
            return Err(Error::UnsupportedSchema);
        }
        field.choices = parse_enum_choices(choices, items.get("enumNames"), limits, wire)?;
    } else {
        return Err(Error::InvalidSchema);
    }
    if field.choices.is_empty() {
        return Err(Error::InvalidSchema);
    }
    Ok(())
}

fn bounded_choice_list<'schema>(value: &'schema Value, limits: &Limits) -> Result<&'schema [Value], Error> {
    let Some(items) = value.as_array() else {
        return Err(Error::InvalidSchema);
    };
    if items.is_empty() || items.len() > limits.max_options {
        return Err(Error::InvalidSchema);
    }
    Ok(items)
}

fn parse_titled_choices(value: &Value, limits: &Limits, allow_description: bool) -> Result<Vec<Choice>, Error> {
    let items = bounded_choice_list(value, limits)?;
    let mut choices: Vec<Choice> = Vec::with_capacity(items.len());
    for item in items {
        let Some(object) = item.as_object() else {
            return Err(Error::InvalidSchema);
        };
        let (Some(const_value), Some(title)) = (object.get("const"), object.get("title")) else {
            return Err(Error::InvalidSchema);
        };
        let Some(const_value) = const_value.as_str() else {
            return Err(Error::UnsupportedSchema);
        };
        let mut choice = Choice {
            value: const_value.to_owned(),
            title: copy_string(title, limits.max_label_bytes, Error::InvalidSchema)?,
            description: None,
        };
        if choices.iter().any(|prior| prior.value == choice.value) {
            return Err(Error::InvalidSchema);
        }
        if let Some(description) = object.get("description") {
            if !allow_description {
                return Err(Error::UnsupportedSchema);
            }
            choice.description = Some(copy_string(description, limits.max_label_bytes, Error::InvalidSchema)?);
        }
        choices.push(choice);
    }
    Ok(choices)
}

fn parse_enum_choices(
    value: &Value,
    enum_names: Option<&Value>,
    limits: &Limits,
    wire: Wire,
) -> Result<Vec<Choice>, Error> {
    let items = bounded_choice_list(value, limits)?;
    let mut choices: Vec<Choice> = Vec::with_capacity(items.len());
    if wire == Wire::Acp && enum_names.is_some() {
        return Err(Error::UnsupportedSchema);
    }
    let names = match enum_names {
        None => None,
        Some(names) => match names.as_array() {
            Some(names) if names.len() == items.len() => Some(names),
            _ => return Err(Error::InvalidSchema),
        },
    };
    for (index, item) in items.iter().enumerate() {
        let Some(text) = item.as_str() else {
            return Err(Error::UnsupportedSchema);
        };
        let title_value = names.map_or(item, |names| &names[index]);
        let choice = Choice {
            value: text.to_owned(),
            title: copy_string(title_value, limits.max_label_bytes, Error::InvalidSchema)?,
            description: None,
        };
        if choices.iter().any(|prior| prior.value == choice.value) {
            return Err(Error::InvalidSchema);
        }
        choices.push(choice);
    }
    Ok(choices)
}

/// Reads a request out of the `elicitation/create` params.
///
/// # Errors
///
/// [`Error::UnsupportedMode`] for a mode this wire does not carry,
/// [`Error::LimitExceeded`] for anything past `limits`, [`Error::InvalidUrl`]
/// or [`Error::InsecureUrl`] for a URL nobody should be sent to,
/// [`Error::SecretField`] for a form that asks for a credential, and
/// [`Error::InvalidRequest`] for everything else that is malformed.
pub fn parse_request(wire: Wire, params_json: &str, limits: &Limits) -> Result<Request, Error> {
    if params_json.len() > limits.max_request_bytes {
        return Err(Error::LimitExceeded);
    }
    let params: Value = serde_json::from_str(params_json).map_err(|_| Error::InvalidRequest)?;
    let Some(object) = params.as_object() else {
        return Err(Error::InvalidRequest);
    };

    let mode = parse_mode(wire, object.get("mode"));
    if mode == Mode::Unknown {
        return Err(Error::UnsupportedMode);
    }

    let Some(message_value) = object.get("message") else {
        return Err(Error::InvalidRequest);
    };
    let mut request = Request {
        wire,
        mode,
        message: copy_string(message_value, limits.max_message_bytes, Error::InvalidRequest)?,
        raw_params_json: params_json.to_owned(),
        requested_schema_json: None,
        url: None,
        url_host: None,
        elicitation_id: None,
    };

    match mode {
        Mode::Form => {
            let Some(schema) = object.get("requestedSchema") else {
                return Err(Error::InvalidRequest);
            };
            request.requested_schema_json = Some(stringify_bounded(schema, limits.max_schema_bytes)?);
            parse_form_schema_value(wire, schema, limits)?;
        }
        Mode::Url => {
            if object.contains_key("requestedSchema") {
                return Err(Error::InvalidRequest);
            }
            let Some(url_value) = object.get("url") else {
                return Err(Error::InvalidRequest);
            };
            let url = copy_string(url_value, limits.max_string_bytes, Error::InvalidRequest)?;
            request.url_host = Some(classify_url(&url, limits)?);
            request.url = Some(url);
            if wire == Wire::Acp || wire == Wire::LegacyMcp202511 {
                let Some(id_value) = object.get("elicitationId") else {
                    return Err(Error::InvalidRequest);
                };
                request.elicitation_id = Some(copy_string(id_value, limits.max_name_bytes, Error::InvalidRequest)?);
            } else if object.contains_key("elicitationId") {
                return Err(Error::InvalidRequest);
            }
        }
        Mode::Unknown => unreachable!("an unknown mode was already refused"),
    }
    Ok(request)
}

fn parse_mode(wire: Wire, mode: Option<&Value>) -> Mode {
    let Some(mode) = mode else {
        return if wire == Wire::Acp { Mode::Unknown } else { Mode::Form };
    };
    if wire == Wire::LegacyMcp202506 {
        return Mode::Unknown;
    }
    match mode.as_str() {
        Some("form") => Mode::Form,
        Some("url") => Mode::Url,
        _ => Mode::Unknown,
    }
}

fn classify_url(url: &str, limits: &Limits) -> Result<String, Error> {
    if url.is_empty() || url.len() > limits.max_string_bytes || url != url.trim_matches([' ', '\t', '\r', '\n']) {
        return Err(Error::InvalidUrl);
    }
    let parsed = uri::parse(url).map_err(|_| Error::InvalidUrl)?;
    if parsed.host.is_none() || parsed.user.is_some() || parsed.password.is_some() {
        return Err(Error::InvalidUrl);
    }
    let host = parsed.host_bytes(uri::MAX_HOST_NAME_BYTES).ok_or(Error::InvalidUrl)?;
    if host.is_empty() {
        return Err(Error::InvalidUrl);
    }
    if !parsed.scheme.eq_ignore_ascii_case("https") && !is_loopback_http(&parsed, &host) {
        return Err(Error::InsecureUrl);
    }
    String::from_utf8(host.into_owned()).map_err(|_| Error::InvalidUrl)
}

fn is_loopback_http(parsed: &uri::Uri<'_>, host: &[u8]) -> bool {
    if !parsed.scheme.eq_ignore_ascii_case("http") {
        return false;
    }
    host.eq_ignore_ascii_case(b"localhost") || host == b"127.0.0.1" || host == b"[::1]"
}

/// Reads the `2025-11-25` URL-required error data.
///
/// Older legacy revisions define neither this error nor URL mode, so a request
/// that arrives on one of them is refused before anybody is sent anywhere.
///
/// # Errors
///
/// [`Error::UnsupportedMode`] on any other wire, and otherwise whatever
/// [`parse_request`] reports for the first entry that does not hold up. Two
/// entries naming one identifier is [`Error::InvalidRequest`], because the
/// completion notification could not say which of them it closed.
pub fn parse_legacy_url_required(wire: Wire, data_json: &str, limits: &Limits) -> Result<UrlRequired, Error> {
    if wire != Wire::LegacyMcp202511 {
        return Err(Error::UnsupportedMode);
    }
    if data_json.len() > limits.max_response_bytes {
        return Err(Error::LimitExceeded);
    }
    let data: Value = serde_json::from_str(data_json).map_err(|_| Error::InvalidRequest)?;
    let Some(object) = data.as_object() else {
        return Err(Error::InvalidRequest);
    };
    let Some(elicitations) = object.get("elicitations").and_then(Value::as_array) else {
        return Err(Error::InvalidRequest);
    };
    if elicitations.is_empty() || elicitations.len() > limits.max_options {
        return Err(Error::InvalidRequest);
    }

    let mut requests = Vec::with_capacity(elicitations.len());
    let mut seen: HashSet<String> = HashSet::new();
    for value in elicitations {
        if !value.is_object() {
            return Err(Error::InvalidRequest);
        }
        let params_json = stringify_bounded(value, limits.max_request_bytes)?;
        let request = parse_request(Wire::LegacyMcp202511, &params_json, limits)?;
        if request.mode != Mode::Url {
            return Err(Error::InvalidRequest);
        }
        let Some(id) = request.elicitation_id.clone() else {
            return Err(Error::InvalidRequest);
        };
        if !seen.insert(id) {
            return Err(Error::InvalidRequest);
        }
        requests.push(request);
    }
    Ok(UrlRequired { requests })
}

/// Checks a response against the request it answers.
///
/// # Errors
///
/// [`Error::UnsupportedAction`] for an action nobody can act on,
/// [`Error::LimitExceeded`] for a response past `limits`, and
/// [`Error::InvalidResponse`] when the content does not satisfy the schema the
/// request asked with.
pub fn validate_response(request: &Request, response_json: &str, limits: &Limits) -> Result<Action, Error> {
    if response_json.len() > limits.max_response_bytes {
        return Err(Error::LimitExceeded);
    }
    let response: Value = serde_json::from_str(response_json).map_err(|_| Error::InvalidResponse)?;
    let Some(object) = response.as_object() else {
        return Err(Error::InvalidResponse);
    };
    let Some(action_value) = object.get("action") else {
        return Err(Error::InvalidResponse);
    };
    let action = parse_action(action_value);
    if action == Action::Unknown {
        return Err(Error::UnsupportedAction);
    }
    let content = object.get("content");
    if action != Action::Accept {
        return Ok(action);
    }
    match request.mode {
        Mode::Url => {
            if content.is_some() {
                return Err(Error::InvalidResponse);
            }
        }
        Mode::Form => {
            let Some(value) = content else {
                return Err(Error::InvalidResponse);
            };
            let Some(schema_json) = request.requested_schema_json.as_deref() else {
                return Err(Error::InvalidRequest);
            };
            let form = parse_form_schema(request.wire, schema_json, limits)?;
            validate_form_content(&form, value, limits)?;
        }
        Mode::Unknown => return Err(Error::UnsupportedMode),
    }
    Ok(action)
}

/// Produces the smallest response safe to place on the originating MCP wire.
///
/// In particular, ignored ACP fields and content attached to decline, cancel or
/// URL consent are never forwarded to the MCP server: the server asked one
/// question, and it is told the answer to that question and nothing else.
///
/// # Errors
///
/// Whatever [`validate_response`] reports, and [`Error::LimitExceeded`] when
/// the canonical form is itself past `limits`.
pub fn canonical_response(request: &Request, response_json: &str, limits: &Limits) -> Result<String, Error> {
    let action = validate_response(request, response_json, limits)?;
    let response: Value = serde_json::from_str(response_json).map_err(|_| Error::InvalidResponse)?;

    let mut out = String::from("{\"action\":\"");
    out.push_str(action.label());
    out.push('"');
    if action == Action::Accept && request.mode == Mode::Form {
        let Some(content) = response.as_object().and_then(|object| object.get("content")) else {
            return Err(Error::InvalidResponse);
        };
        out.push_str(",\"content\":");
        out.push_str(&serde_json::to_string(content).expect(SERIALIZE_CANNOT_FAIL));
    }
    out.push('}');
    if out.len() > limits.max_response_bytes {
        return Err(Error::LimitExceeded);
    }
    Ok(out)
}

fn validate_form_content(form: &FormSchema, content: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(object) = content.as_object() else {
        return Err(Error::InvalidResponse);
    };
    if object.len() > form.fields.len() {
        return Err(Error::InvalidResponse);
    }
    for field in &form.fields {
        match object.get(&field.name) {
            None if field.required => return Err(Error::InvalidResponse),
            None => continue,
            Some(value) => validate_field_value(field, value, limits)?,
        }
    }
    for name in object.keys() {
        if !form.fields.iter().any(|field| field.name == *name) {
            return Err(Error::InvalidResponse);
        }
    }
    Ok(())
}

/// Validates one already-encoded field value without exposing it in an error.
///
/// UI adapters use this before advancing to the next field so constraint
/// failures can be reported while the value remains confined to the adapter.
///
/// # Errors
///
/// [`Error::LimitExceeded`] for a value past `limits`, and
/// [`Error::InvalidResponse`] for one the field would not accept.
pub fn validate_field_json(field: &Field, value_json: &str, limits: &Limits) -> Result<(), Error> {
    if value_json.len() > limits.max_response_bytes {
        return Err(Error::LimitExceeded);
    }
    let value: Value = serde_json::from_str(value_json).map_err(|_| Error::InvalidResponse)?;
    validate_field_value(field, &value, limits)
}

fn validate_field_value(field: &Field, value: &Value, limits: &Limits) -> Result<(), Error> {
    match field.kind {
        FieldKind::String => validate_string_value(field, value, limits),
        FieldKind::Number | FieldKind::Integer => validate_number_value(field, value, limits),
        FieldKind::Boolean => {
            if value.is_boolean() {
                Ok(())
            } else {
                Err(Error::InvalidResponse)
            }
        }
        FieldKind::SingleSelect => match value.as_str() {
            Some(text) if choice_contains(&field.choices, text) => Ok(()),
            _ => Err(Error::InvalidResponse),
        },
        FieldKind::MultiSelect => validate_multi_select_value(field, value),
    }
}

fn validate_string_value(field: &Field, value: &Value, limits: &Limits) -> Result<(), Error> {
    let Some(text) = value.as_str() else {
        return Err(Error::InvalidResponse);
    };
    if text.len() > limits.max_string_bytes {
        return Err(Error::InvalidResponse);
    }
    let rune_count = text.chars().count();
    if field.min_length.is_some_and(|minimum| rune_count < minimum)
        || field.max_length.is_some_and(|maximum| rune_count > maximum)
    {
        return Err(Error::InvalidResponse);
    }
    if let Some(pattern) = field.pattern.as_deref()
        && !pattern_matches(pattern, text, limits)?
    {
        return Err(Error::InvalidResponse);
    }
    if valid_format(field.format, text) {
        Ok(())
    } else {
        Err(Error::InvalidResponse)
    }
}

fn validate_number_value(field: &Field, value: &Value, limits: &Limits) -> Result<(), Error> {
    let number = number::from_value(value, &exact_number_limits(limits))
        .map_err(|_| Error::InvalidResponse)?
        .ok_or(Error::InvalidResponse)?;
    if field.kind == FieldKind::Integer && !number.is_integer() {
        return Err(Error::InvalidResponse);
    }
    if field.minimum.as_ref().is_some_and(|minimum| number < *minimum)
        || field.maximum.as_ref().is_some_and(|maximum| number > *maximum)
    {
        return Err(Error::InvalidResponse);
    }
    if let Some(multiple) = field.multiple_of.as_ref()
        && !number
            .is_multiple_of(multiple, &exact_number_limits(limits))
            .map_err(|_| Error::InvalidResponse)?
    {
        return Err(Error::InvalidResponse);
    }
    Ok(())
}

fn validate_multi_select_value(field: &Field, value: &Value) -> Result<(), Error> {
    let Some(items) = value.as_array() else {
        return Err(Error::InvalidResponse);
    };
    if items.len() > field.choices.len()
        || field.min_items.is_some_and(|minimum| items.len() < minimum)
        || field.max_items.is_some_and(|maximum| items.len() > maximum)
    {
        return Err(Error::InvalidResponse);
    }
    for (index, item) in items.iter().enumerate() {
        let Some(text) = item.as_str() else {
            return Err(Error::InvalidResponse);
        };
        if !choice_contains(&field.choices, text) {
            return Err(Error::InvalidResponse);
        }
        if items[..index].iter().any(|prior| prior.as_str() == Some(text)) {
            return Err(Error::InvalidResponse);
        }
    }
    Ok(())
}

fn choice_contains(choices: &[Choice], value: &str) -> bool {
    choices.iter().any(|choice| choice.value == value)
}

fn contains_key_recursive(value: &Value, needle: &str, max_nodes: usize) -> bool {
    let mut remaining = max_nodes;
    contains_key_recursive_bounded(value, needle, &mut remaining)
}

fn contains_key_recursive_bounded(value: &Value, needle: &str, remaining: &mut usize) -> bool {
    if *remaining == 0 {
        return true;
    }
    *remaining -= 1;
    match value {
        Value::Object(object) => object
            .iter()
            .any(|(key, item)| key == needle || contains_key_recursive_bounded(item, needle, remaining)),
        Value::Array(items) => items
            .iter()
            .any(|item| contains_key_recursive_bounded(item, needle, remaining)),
        _ => false,
    }
}

fn is_secret_field(name: &str, title: Option<&str>) -> bool {
    contains_secret_term(name) || title.is_some_and(contains_secret_term)
}

fn contains_secret_term(value: &str) -> bool {
    const SINGLE_TERMS: [&[u8]; 36] = [
        b"token",
        b"secret",
        b"credential",
        b"credentials",
        b"password",
        b"passcode",
        b"passphrase",
        b"otp",
        b"pin",
        b"r-key01",
        b"apitoken",
        b"accesstoken",
        b"refreshtoken",
        b"authtoken",
        b"bearertoken",
        b"r-private1",
        b"r-secret1",
        b"signingkey",
        b"sshkey",
        b"clientsecret",
        b"authorizationcode",
        b"recoverycode",
        b"backupcode",
        b"seedphrase",
        b"recoveryphrase",
        b"creditcard",
        b"cardnumber",
        b"securitycode",
        b"paymentcredential",
        b"paymentcredentials",
        b"bankaccount",
        b"socialsecurity",
        b"cvv",
        b"cvc",
        b"paymentcard",
        b"paymenttoken",
    ];
    const TWO_WORD_TERMS: [(&[u8], &[u8]); 25] = [
        (b"api", b"key"),
        (b"api", b"token"),
        (b"access", b"token"),
        (b"refresh", b"token"),
        (b"auth", b"token"),
        (b"bearer", b"token"),
        (b"private", b"key"),
        (b"secret", b"key"),
        (b"signing", b"key"),
        (b"ssh", b"key"),
        (b"client", b"secret"),
        (b"authorization", b"code"),
        (b"recovery", b"code"),
        (b"backup", b"code"),
        (b"seed", b"phrase"),
        (b"recovery", b"phrase"),
        (b"credit", b"card"),
        (b"card", b"number"),
        (b"security", b"code"),
        (b"payment", b"credential"),
        (b"payment", b"credentials"),
        (b"payment", b"card"),
        (b"payment", b"token"),
        (b"bank", b"account"),
        (b"social", b"security"),
    ];

    let bytes = value.as_bytes();
    let mut cursor = 0;
    let mut previous: Option<&[u8]> = None;
    while let Some(word) = next_normalized_word(bytes, &mut cursor) {
        if SINGLE_TERMS.iter().any(|term| word.eq_ignore_ascii_case(term)) {
            return true;
        }
        if let Some(prior) = previous
            && TWO_WORD_TERMS
                .iter()
                .any(|(first, second)| prior.eq_ignore_ascii_case(first) && word.eq_ignore_ascii_case(second))
        {
            return true;
        }
        previous = Some(word);
    }
    false
}

/// Splits off the next word, treating punctuation, case changes and the
/// digit-to-letter boundary as separators, so `apiKey`, `api_key` and `APIKey`
/// are all read as the same two words.
fn next_normalized_word<'text>(value: &'text [u8], cursor: &mut usize) -> Option<&'text [u8]> {
    while *cursor < value.len() && !value[*cursor].is_ascii_alphanumeric() {
        *cursor += 1;
    }
    if *cursor == value.len() {
        return None;
    }
    let start = *cursor;
    let mut index = start + 1;
    while index < value.len() && value[index].is_ascii_alphanumeric() {
        let current = value[index];
        let previous = value[index - 1];
        if current.is_ascii_uppercase() && (previous.is_ascii_lowercase() || previous.is_ascii_digit()) {
            *cursor = index;
            return Some(&value[start..index]);
        }
        if current.is_ascii_lowercase()
            && previous.is_ascii_uppercase()
            && index > start + 1
            && value[index - 2].is_ascii_uppercase()
        {
            *cursor = index - 1;
            return Some(&value[start..index - 1]);
        }
        index += 1;
    }
    *cursor = index;
    Some(&value[start..index])
}

fn optional_usize(object: &Map<String, Value>, name: &str, maximum: usize) -> Result<Option<usize>, Error> {
    let Some(value) = object.get(name) else {
        return Ok(None);
    };
    let Value::Number(number) = value else {
        return Err(Error::InvalidSchema);
    };
    let integer: i64 = number.to_string().parse().map_err(|_| Error::InvalidSchema)?;
    if integer < 0 {
        return Err(Error::InvalidSchema);
    }
    let converted = usize::try_from(integer).map_err(|_| Error::LimitExceeded)?;
    if converted > maximum {
        return Err(Error::LimitExceeded);
    }
    Ok(Some(converted))
}

fn optional_exact_number(object: &Map<String, Value>, name: &str, limits: &Limits) -> Result<Option<Number>, Error> {
    let Some(value) = object.get(name) else {
        return Ok(None);
    };
    match number::from_value(value, &exact_number_limits(limits)) {
        Ok(Some(number)) => Ok(Some(number)),
        Ok(None) | Err(NumberError::Invalid) => Err(Error::InvalidSchema),
        Err(NumberError::LimitExceeded) => Err(Error::LimitExceeded),
    }
}

fn exact_number_limits(limits: &Limits) -> number::Limits {
    number::Limits {
        max_lexeme_bytes: limits.max_number_bytes,
        max_exponent_abs: limits.max_number_exponent_abs,
        max_expanded_digits: limits.max_number_expanded_digits,
    }
}

fn classify_format(value: &str) -> Format {
    match value {
        "email" => Format::Email,
        "uri" => Format::Uri,
        "date" => Format::Date,
        "date-time" => Format::DateTime,
        _ => Format::Unknown,
    }
}

fn valid_format(format: Format, value: &str) -> bool {
    match format {
        Format::None | Format::Unknown => true,
        Format::Email => simple_email(value),
        Format::Uri => uri::parse(value).is_ok(),
        Format::Date => valid_date(value.as_bytes()),
        Format::DateTime => valid_date_time(value.as_bytes()),
    }
}

fn simple_email(value: &str) -> bool {
    let Some(at) = value.find('@') else {
        return false;
    };
    if at == 0 || at + 1 >= value.len() {
        return false;
    }
    let rest = &value[at + 1..];
    !rest.contains('@') && rest.contains('.')
}

fn valid_date(value: &[u8]) -> bool {
    if value.len() != 10 || value[4] != b'-' || value[7] != b'-' {
        return false;
    }
    let (Some(year), Some(month), Some(day)) = (
        parse_unsigned(&value[0..4]),
        parse_unsigned(&value[5..7]),
        parse_unsigned(&value[8..10]),
    ) else {
        return false;
    };
    if year == 0 || month == 0 || month > 12 || day == 0 {
        return false;
    }
    let days: [u32; 12] = [
        31,
        if is_leap_year(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    day <= days[month as usize - 1]
}

fn valid_date_time(value: &[u8]) -> bool {
    if value.len() < 20
        || !valid_date(&value[0..10])
        || (value[10] != b'T' && value[10] != b't')
        || value[13] != b':'
        || value[16] != b':'
    {
        return false;
    }
    let (Some(hour), Some(minute), Some(second)) = (
        parse_unsigned(&value[11..13]),
        parse_unsigned(&value[14..16]),
        parse_unsigned(&value[17..19]),
    ) else {
        return false;
    };
    if hour > 23 || minute > 59 || second > 60 {
        return false;
    }

    let mut index = 19;
    if index < value.len() && value[index] == b'.' {
        index += 1;
        let fraction_start = index;
        while index < value.len() && value[index].is_ascii_digit() {
            index += 1;
        }
        if index == fraction_start {
            return false;
        }
    }
    if index + 1 == value.len() && (value[index] == b'Z' || value[index] == b'z') {
        return true;
    }
    if index + 6 != value.len() || (value[index] != b'+' && value[index] != b'-') || value[index + 3] != b':' {
        return false;
    }
    let (Some(offset_hour), Some(offset_minute)) = (
        parse_unsigned(&value[index + 1..index + 3]),
        parse_unsigned(&value[index + 4..index + 6]),
    ) else {
        return false;
    };
    offset_hour <= 23 && offset_minute <= 59
}

const fn is_leap_year(year: u32) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn parse_unsigned(value: &[u8]) -> Option<u32> {
    let digits = match value.split_first() {
        Some((b'+', rest)) => rest,
        _ => value,
    };
    if digits.is_empty() {
        return None;
    }
    let mut parsed: u32 = 0;
    let mut previous_was_separator = true;
    for byte in digits {
        if *byte == b'_' {
            if previous_was_separator {
                return None;
            }
            previous_was_separator = true;
            continue;
        }
        let digit = char::from(*byte).to_digit(10)?;
        parsed = parsed.checked_mul(10)?.checked_add(digit)?;
        previous_was_separator = false;
    }
    if previous_was_separator {
        return None;
    }
    Some(parsed)
}

fn pattern_limits(limits: &Limits) -> pattern::Limits {
    pattern::Limits {
        max_depth: limits.max_pattern_depth,
        max_states: limits.max_pattern_states,
        max_repeat: limits.max_pattern_repeat,
        max_steps: limits.max_pattern_steps,
    }
}

fn validate_pattern(source: &str, limits: &Limits) -> Result<(), Error> {
    pattern::validate(source, &pattern_limits(limits)).map_err(|error| match error {
        PatternError::Invalid => Error::InvalidSchema,
        PatternError::LimitExceeded => Error::LimitExceeded,
    })
}

fn pattern_matches(source: &str, input: &str, limits: &Limits) -> Result<bool, Error> {
    let mut steps = 0;
    pattern::matches(source, input, &pattern_limits(limits), &mut steps).map_err(|error| match error {
        PatternError::Invalid => Error::InvalidSchema,
        PatternError::LimitExceeded => Error::LimitExceeded,
    })
}

fn copy_string(value: &Value, max_bytes: usize, invalid: Error) -> Result<String, Error> {
    match value.as_str() {
        Some(text) if text.len() <= max_bytes => Ok(text.to_owned()),
        _ => Err(invalid),
    }
}

fn stringify_bounded(value: &Value, max_bytes: usize) -> Result<String, Error> {
    let text = serde_json::to_string(value).expect(SERIALIZE_CANNOT_FAIL);
    if text.len() > max_bytes {
        return Err(Error::LimitExceeded);
    }
    Ok(text)
}

/// Which ACP call an elicitation is being projected onto.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AcpProjectionScope<'scope> {
    /// A session, and the tool call inside it when there is one.
    Session {
        /// The session the elicitation belongs to.
        session_id: &'scope str,
        /// The tool call it was raised from.
        tool_call_id: Option<&'scope str>,
    },
    /// A single JSON-RPC request.
    Request(AcpRequestId<'scope>),
}

fn push_json_string(out: &mut String, value: &str) {
    out.push_str(&serde_json::to_string(value).expect(TEXT_SERIALIZE_CANNOT_FAIL));
}

/// Projects a validated modern MCP request onto ACP's distinct direct-request
/// wire. ACP requires an explicit mode, excludes MCP's `$schema` and
/// compatibility-only `enumNames`, and owns its own URL elicitation id.
///
/// # Errors
///
/// [`Error::InvalidRequest`] for a request that did not arrive over MCP or that
/// is missing what the target mode needs, [`Error::UnsupportedMode`] for a mode
/// ACP does not carry, and [`Error::LimitExceeded`] for a projection past
/// `limits`.
pub fn project_to_acp_create_params(
    request: &Request,
    scope: AcpProjectionScope<'_>,
    url_elicitation_id: Option<&str>,
    display_message: Option<&str>,
    limits: &Limits,
) -> Result<String, Error> {
    if request.wire != Wire::ModernMcp && !request.wire.is_legacy() {
        return Err(Error::InvalidRequest);
    }
    let parsed: Value = serde_json::from_str(&request.raw_params_json).map_err(|_| Error::InvalidRequest)?;
    let Some(params) = parsed.as_object() else {
        return Err(Error::InvalidRequest);
    };

    let mut out = String::new();
    out.push('{');
    match scope {
        AcpProjectionScope::Session {
            session_id,
            tool_call_id,
        } => {
            if session_id.is_empty() || session_id.len() > limits.max_name_bytes {
                return Err(Error::InvalidRequest);
            }
            out.push_str("\"sessionId\":");
            push_json_string(&mut out, session_id);
            if let Some(tool_call_id) = tool_call_id {
                if tool_call_id.is_empty() || tool_call_id.len() > limits.max_name_bytes {
                    return Err(Error::InvalidRequest);
                }
                out.push_str(",\"toolCallId\":");
                push_json_string(&mut out, tool_call_id);
            }
        }
        AcpProjectionScope::Request(request_id) => {
            out.push_str("\"requestId\":");
            match request_id {
                AcpRequestId::Integer(value) => out.push_str(&value.to_string()),
                AcpRequestId::String(value) => {
                    if value.is_empty() || value.len() > limits.max_name_bytes {
                        return Err(Error::InvalidRequest);
                    }
                    push_json_string(&mut out, value);
                }
            }
        }
    }
    out.push_str(",\"mode\":");
    push_json_string(&mut out, request.mode.label());
    out.push_str(",\"message\":");
    push_json_string(&mut out, display_message.unwrap_or(&request.message));
    match request.mode {
        Mode::Form => {
            let Some(schema) = params.get("requestedSchema") else {
                return Err(Error::InvalidRequest);
            };
            out.push_str(",\"requestedSchema\":");
            let mut remaining = schema_node_limit(limits);
            write_acp_schema_value(&mut out, schema, &mut remaining)?;
        }
        Mode::Url => {
            let Some(id) = url_elicitation_id else {
                return Err(Error::InvalidRequest);
            };
            if id.is_empty() || id.len() > limits.max_name_bytes {
                return Err(Error::InvalidRequest);
            }
            let Some(url) = request.url.as_deref() else {
                return Err(Error::InvalidRequest);
            };
            out.push_str(",\"url\":");
            push_json_string(&mut out, url);
            out.push_str(",\"elicitationId\":");
            push_json_string(&mut out, id);
        }
        Mode::Unknown => return Err(Error::UnsupportedMode),
    }
    if let Some(metadata) = params.get("_meta") {
        if !metadata.is_object() {
            return Err(Error::InvalidRequest);
        }
        out.push_str(",\"_meta\":");
        out.push_str(&serde_json::to_string(metadata).expect(SERIALIZE_CANNOT_FAIL));
    }
    out.push('}');
    if out.len() > limits.max_request_bytes {
        return Err(Error::LimitExceeded);
    }
    parse_request(Wire::Acp, &out, limits)?;
    Ok(out)
}

fn write_acp_schema_value(out: &mut String, schema: &Value, remaining: &mut usize) -> Result<(), Error> {
    if *remaining == 0 {
        return Err(Error::LimitExceeded);
    }
    *remaining -= 1;
    match schema {
        Value::Object(object) => {
            out.push('{');
            let mut wrote = false;
            for (key, value) in object {
                if key == "$schema" || key == "enumNames" {
                    continue;
                }
                if wrote {
                    out.push(',');
                }
                wrote = true;
                push_json_string(out, key);
                out.push(':');
                write_acp_schema_value(out, value, remaining)?;
            }
            out.push('}');
        }
        Value::Array(array) => {
            out.push('[');
            for (index, item) in array.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_acp_schema_value(out, item, remaining)?;
            }
            out.push(']');
        }
        other => out.push_str(&serde_json::to_string(other).expect(SERIALIZE_CANNOT_FAIL)),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
