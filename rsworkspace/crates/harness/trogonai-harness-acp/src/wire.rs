//! The ACP wire shapes this agent writes and reads, kept apart by protocol
//! revision.
//!
//! [`v1`] holds everything a protocol version 1 client is sent, and
//! [`v1::requests`] everything one sends, replies included. [`v2`] holds
//! the version 2 spellings as they are written, before any connection can
//! settle on that revision. Each revision has its module, and the functions here that take a
//! [`ProtocolVersion`] are where a connection's negotiated revision picks
//! between them. Callers that can only ever be speaking one revision name its
//! module directly.
//!
//! What has to be read before any revision is settled is here too: the method
//! a frame names, and the `initialize` request that settles the revision.
//! [`trogonai`] reads what this agent adds on top of the protocol, which
//! belongs to no revision either.
//!
//! [`StopReason`], [`ToolCallKind`], [`ToolCallStatus`] and [`NoticeSeverity`]
//! are exported from here as well: session and turn code decides them, and
//! each revision's module owns the string they go by on its wire. [`Update`]
//! is how that code says what happened in a session, and [`session_update`]
//! is where the settled revision turns it into bytes. What a session offers
//! when it is opened or listed, such as [`ConfigOption`] and
//! [`SessionSummary`], is said the same way and rendered by
//! [`session_setup_response`], [`config_options_response`] and
//! [`session_list_response`]. How a turn ended and what a person is asked
//! before a tool call runs are rendered by [`prompt_response`] and
//! [`permission_request_params`].

mod permission;
mod session;
pub mod trogonai;
mod update;
pub mod v1;
pub mod v2;
mod vocabulary;

pub use permission::{PermissionOption, PermissionPrompt};
pub use session::{
    ConfigCategory, ConfigChoice, ConfigOption, ModeSummary, SessionSetup, SessionSummary, SlashCommand,
};
pub use update::Update;
pub use vocabulary::{McpToolIdentity, NoticeSeverity, StopReason, ToolCallKind, ToolCallMeta, ToolCallStatus};

use trogonai_harness_host::entropy::Entropy;
use trogonai_harness_mcp::elicitation::{Capabilities, parse_acp_capabilities};
use trogonai_harness_types::ProviderUsage;

/// Sixteen random bytes as lowercase hex, which is how every ACP message names itself.
#[must_use]
pub fn generate_message_id(entropy: &dyn Entropy) -> String {
    let mut bytes = [0_u8; 16];
    entropy.fill(&mut bytes);
    trogonai_harness_types::hex::encode(&bytes)
}

/// A revision of the protocol this agent can speak on a connection.
///
/// It is an enum rather than a constant so that the revision a connection
/// settled on is a value the connection carries, and each revision is a
/// variant the compiler makes every revision-dependent `match` answer for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProtocolVersion {
    /// ACP protocol version 1.
    #[default]
    V1,
    /// ACP protocol version 2.
    ///
    /// A connection settles on it when the client offers it and the serving
    /// arm lists, resumes and closes sessions. It answers a prompt when the
    /// message is accepted rather than when the turn ends, and restores
    /// sessions through `session/resume` rather than `session/load`.
    V2,
}

/// No revision this agent can serve is at or below the one a client offered.
///
/// Version 2 answers this with `-32022` and these two members, so a client
/// can tell from `supported` whether retrying with another offer would help.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Unsupported protocol version")]
pub struct UnsupportedProtocolVersionError {
    /// The revision the client offered.
    pub requested: u16,
    /// Every revision the serving arm could have settled on, oldest first.
    pub supported: Vec<u16>,
}

/// The name this type had before the `Error` suffix.
pub type UnsupportedProtocolVersion = UnsupportedProtocolVersionError;

impl ProtocolVersion {
    /// The newest revision a connection can settle on.
    pub const LATEST: Self = Self::V2;

    /// Every revision a connection can settle on, oldest first. A revision
    /// joins once its lifecycles are in place, which is not the same moment
    /// it gains a variant.
    const SETTLEABLE: &'static [Self] = &[Self::V1, Self::V2];

    /// Every revision this agent can read and write, oldest first.
    const KNOWN: &'static [Self] = &[Self::V1, Self::V2];

    /// Settles the revision for a connection whose client offered `offered`,
    /// served by an arm that answers `methods`.
    ///
    /// The answer is the newest revision at or below the offer that the arm
    /// can meet, as version 2 requires; version 1 behaves the same for every
    /// offer of 1 or more. A revision the arm cannot meet is passed over
    /// rather than promised: version 2 makes listing, resuming and closing
    /// sessions part of its baseline.
    ///
    /// # Errors
    ///
    /// Returns [`UnsupportedProtocolVersionError`] when no such revision exists,
    /// which today means an offer of 0.
    pub fn negotiate(offered: u16, methods: SessionMethods) -> Result<Self, UnsupportedProtocolVersionError> {
        Self::settle(Self::SETTLEABLE, offered, methods)
    }

    /// [`Self::negotiate`] over the revisions in `settleable`.
    fn settle(
        settleable: &[Self],
        offered: u16,
        methods: SessionMethods,
    ) -> Result<Self, UnsupportedProtocolVersionError> {
        let served = || {
            settleable
                .iter()
                .copied()
                .filter(move |version| version.served_by(methods))
        };
        served()
            .rev()
            .find(|version| version.number() <= offered)
            .ok_or_else(|| UnsupportedProtocolVersionError {
                requested: offered,
                supported: served().map(Self::number).collect(),
            })
    }

    /// The revision an `initialize` offering `offered` is written in: the
    /// newest this agent knows at or below it, whether or not a connection
    /// can settle on it yet. A client offering 3 sends the revision 3 shape,
    /// which can only be read as far as the newest one known.
    fn read_as(offered: u16) -> Self {
        Self::KNOWN
            .iter()
            .copied()
            .rev()
            .find(|version| version.number() <= offered)
            .unwrap_or(Self::V1)
    }

    /// Whether an arm answering `methods` meets everything this revision
    /// requires of every agent.
    const fn served_by(self, methods: SessionMethods) -> bool {
        match self {
            Self::V1 => true,
            Self::V2 => methods.list && methods.resume && methods.close,
        }
    }

    /// Whether a client speaking this revision can call `method`.
    ///
    /// Revisions add and drop methods, so a frame naming one its revision
    /// lacks is answered as an unknown method rather than handled as if the
    /// client had spoken another revision.
    #[must_use]
    pub const fn defines(self, method: AcpMethod) -> bool {
        match self {
            Self::V1 => v1::defines(method),
            Self::V2 => v2::defines(method),
        }
    }

    /// The number this revision goes by on the wire.
    #[must_use]
    pub const fn number(self) -> u16 {
        match self {
            Self::V1 => 1,
            Self::V2 => 2,
        }
    }
}

// ACP reserves names that start with `_` for extensions on every revision, and
// a client built on an ACP SDK hands only those to its extension handler: a
// bare `libtrogonai/hook` is answered as an unknown method and never reaches
// it. So both revisions are sent the `_` names.

mod constants;
pub use constants::{CONTEXT_PENDING_METHOD, HOOK_METHOD, TOOL_CALL_METHOD};

/// The optional session methods `initialize` can advertise.
///
/// A capability is a promise that the method behind it answers, and which
/// methods answer depends on the arm serving the connection. The arm states
/// them here so the advertisement cannot outrun what it carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionMethods {
    /// `session/load` answers: `loadSession`.
    pub load: bool,
    /// `session/list` answers: `sessionCapabilities.list`.
    pub list: bool,
    /// `session/status` answers for active and saved sessions.
    pub status: bool,
    /// `session/resume` answers: `sessionCapabilities.resume`.
    pub resume: bool,
    /// `session/close` answers: `sessionCapabilities.close`.
    pub close: bool,
}

impl SessionMethods {
    /// No optional session method answers.
    pub const NONE: Self = Self {
        load: false,
        list: false,
        status: false,
        resume: false,
        close: false,
    };

    /// Every optional session method this crate implements answers.
    pub const ALL: Self = Self {
        load: true,
        list: true,
        status: true,
        resume: true,
        close: true,
    };
}

/// The params of the `session/update` that tells `session_id`'s client about
/// `update`, in the revision the connection settled on.
#[must_use]
pub fn session_update(version: ProtocolVersion, session_id: &str, update: &Update<'_>) -> String {
    match version {
        ProtocolVersion::V1 => v1::session_update(session_id, &v1::update(update)),
        ProtocolVersion::V2 => v2::session_update(session_id, &v2::update(update)),
    }
}

/// The result of `session/new`, `session/load` or `session/resume`, in the
/// revision the connection settled on.
#[must_use]
pub fn session_setup_response(version: ProtocolVersion, setup: &SessionSetup<'_>) -> serde_json::Value {
    match version {
        ProtocolVersion::V1 => v1::session_setup_response(setup),
        ProtocolVersion::V2 => v2::session_setup_response(setup),
    }
}

/// The result of `session/set_config_option`, in the revision the connection
/// settled on.
#[must_use]
pub fn config_options_response(version: ProtocolVersion, options: &[ConfigOption]) -> serde_json::Value {
    match version {
        ProtocolVersion::V1 => v1::config_options_response(options),
        ProtocolVersion::V2 => v2::config_options_response(options),
    }
}

/// A status probe reports a snapshot without sending a state transition.
#[derive(serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum SessionStatus {
    Open {
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<v2::ForegroundState>,
    },
    Saved,
}

impl SessionStatus {
    pub(crate) fn response(self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

/// The result of `session/list`, in the revision the connection settled on.
#[must_use]
pub fn session_list_response(version: ProtocolVersion, sessions: &[SessionSummary]) -> serde_json::Value {
    match version {
        ProtocolVersion::V1 => v1::session_list_response(sessions),
        ProtocolVersion::V2 => v2::session_list_response(sessions),
    }
}

/// The result a `session/prompt` is answered with once its turn ended for
/// `reason`, carrying `usage` when the provider reported any, in the revision
/// the connection settled on.
///
/// `None` on a revision that does not hold a prompt open until its turn
/// ends. Version 2 answers with the message's id once it is accepted
/// ([`v2::prompt_response`]) and reports the end as a [`v2::TurnState`], so
/// there is nothing to answer with here.
#[must_use]
pub fn prompt_response(
    version: ProtocolVersion,
    reason: StopReason,
    usage: Option<ProviderUsage>,
) -> Option<serde_json::Value> {
    match version {
        ProtocolVersion::V1 => {
            #[expect(
                clippy::expect_used,
                reason = "a prompt response is built from quoted names and counts, which always parses"
            )]
            let response = serde_json::from_str(&v1::prompt_response(reason, usage))
                .expect("a prompt response is built from quoted names and counts");
            Some(response)
        }
        ProtocolVersion::V2 => None,
    }
}

/// The `params` of the `session/request_permission` request that asks about
/// `prompt`, in the revision the connection settled on.
///
/// It stays text because the call's arguments are spliced in as the model
/// wrote them, so the caller is the one that finds out they do not parse.
#[must_use]
pub fn permission_request_params(version: ProtocolVersion, prompt: &PermissionPrompt<'_>) -> String {
    match version {
        ProtocolVersion::V1 => v1::permission_request_params(prompt),
        ProtocolVersion::V2 => v2::permission_request_params(prompt),
    }
}

/// Reads the params of `session/set_config_option` as a client speaking
/// `version` writes them.
///
/// # Errors
///
/// [`v1::requests::InvalidParamsError`] naming what is missing or malformed.
pub fn parse_set_config_option(
    version: ProtocolVersion,
    params: Option<&serde_json::Value>,
) -> Result<v1::requests::SetConfigOptionRequest<'_>, v1::requests::InvalidParamsError> {
    match version {
        ProtocolVersion::V1 => v1::requests::parse_set_config_option(params),
        ProtocolVersion::V2 => v2::requests::parse_set_config_option(params),
    }
}

/// What this agent tells a client it can do, in the revision the connection
/// settled on.
#[must_use]
pub fn initialize_response(
    version: ProtocolVersion,
    app_version: &str,
    image_prompts: bool,
    methods: SessionMethods,
) -> String {
    match version {
        ProtocolVersion::V1 => v1::initialize_response(app_version, image_prompts, methods),
        ProtocolVersion::V2 => v2::initialize_response_for(app_version, image_prompts, methods),
    }
}

/// A method name an ACP client's request or notification can carry.
///
/// Unrecognized methods parse to [`AcpMethod::Unknown`] rather than failing,
/// so the caller can still route it to a "method not found" response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpMethod {
    /// `$/cancel_request`
    RequestCancel,
    /// `initialize`
    Initialize,
    /// `session/cancel`
    SessionCancel,
    /// `session/new`
    SessionNew,
    /// `session/load`
    SessionLoad,
    /// `session/resume`
    SessionResume,
    /// `session/close`
    SessionClose,
    /// `session/list`
    SessionList,
    /// `session/status`
    SessionStatus,
    /// `session/remove`
    SessionRemove,
    /// `session/prompt`
    SessionPrompt,
    /// `session/set_config_option`
    SessionSetConfigOption,
    /// `session/set_mode`
    SessionSetMode,
    /// `_libtrogonai/checkpoint`, or its older name `libtrogonai/checkpoint`
    LibtrogonaiCheckpoint,
    /// `_libtrogonai/restore`, or its older name `libtrogonai/restore`
    LibtrogonaiRestore,
    /// `_libtrogonai/steer`, or its older name `libtrogonai/steer`
    LibtrogonaiSteer,
    /// `_libtrogonai/fork`, or its older name `libtrogonai/fork`
    LibtrogonaiFork,
    /// `_libtrogonai/new`, or its older name `libtrogonai/new`
    LibtrogonaiNew,
    /// `_libtrogonai/wake`
    LibtrogonaiWake,
    /// Anything else.
    Unknown,
}

impl AcpMethod {
    /// Classifies a request or notification's `method` field, as `version`
    /// defines its methods.
    ///
    /// A name `version` does not define parses to [`AcpMethod::Unknown`], so
    /// the caller answers it the way it answers any other unknown method.
    #[must_use]
    pub fn parse(version: ProtocolVersion, method: &str) -> Self {
        let named = Self::named(method);
        if version.defines(named) { named } else { Self::Unknown }
    }

    /// The method `method` names in any revision this agent speaks.
    ///
    /// ACP reserves names that start with `_` for extensions, and the ACP
    /// SDKs route only those to an agent's extension handler: a client built
    /// on one cannot send `libtrogonai/steer` at all. The `_libtrogonai/*`
    /// names are the ones to use; the bare names stay accepted for hosts
    /// that already send them.
    fn named(method: &str) -> Self {
        match method {
            "$/cancel_request" => Self::RequestCancel,
            "initialize" => Self::Initialize,
            "session/cancel" => Self::SessionCancel,
            "session/new" => Self::SessionNew,
            "session/load" => Self::SessionLoad,
            "session/resume" => Self::SessionResume,
            "session/close" => Self::SessionClose,
            "session/list" => Self::SessionList,
            "session/status" => Self::SessionStatus,
            "session/remove" => Self::SessionRemove,
            "session/prompt" => Self::SessionPrompt,
            "session/set_config_option" => Self::SessionSetConfigOption,
            "session/set_mode" => Self::SessionSetMode,
            "_libtrogonai/checkpoint" | "libtrogonai/checkpoint" => Self::LibtrogonaiCheckpoint,
            "_libtrogonai/restore" | "libtrogonai/restore" => Self::LibtrogonaiRestore,
            "_libtrogonai/steer" | "libtrogonai/steer" => Self::LibtrogonaiSteer,
            "_libtrogonai/fork" | "libtrogonai/fork" => Self::LibtrogonaiFork,
            "_libtrogonai/new" | "libtrogonai/new" => Self::LibtrogonaiNew,
            "_libtrogonai/wake" => Self::LibtrogonaiWake,
            _ => Self::Unknown,
        }
    }

    /// Whether this method belongs to the libtrogonai kernel surface.
    #[must_use]
    pub const fn is_libtrogonai(self) -> bool {
        matches!(
            self,
            Self::LibtrogonaiCheckpoint
                | Self::LibtrogonaiRestore
                | Self::LibtrogonaiSteer
                | Self::LibtrogonaiFork
                | Self::LibtrogonaiNew
                | Self::LibtrogonaiWake
        )
    }
}

/// Why an `initialize` request settles nothing.
///
/// The two are answered with different codes: a client can retry the second
/// with another offer, but not the first.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InitializeRefusalError {
    /// The params are not an `initialize` request's.
    #[error("Invalid initialize params")]
    InvalidParams,
    /// The params are fine, but no revision the serving arm meets is at or
    /// below the offer.
    #[error(transparent)]
    UnsupportedVersion(#[from] UnsupportedProtocolVersionError),
}

/// The name this type had before the `Error` suffix.
pub type InitializeRefusal = InitializeRefusalError;

/// What the client told the runtime about itself when it called `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InitializeRequest {
    /// The revision this connection speaks, settled from the one the client offered.
    pub protocol_version: ProtocolVersion,
    /// The client can read a text file at the runtime's request.
    pub client_fs_read: bool,
    /// The client can write a text file at the runtime's request.
    pub client_fs_write: bool,
    /// The client can open a terminal at the runtime's request.
    pub client_terminal: bool,
    /// The client shows Session Notices: a version 1 client says so with
    /// `session.notices`, and every version 2 client takes them.
    pub client_notices: bool,
    /// Which elicitation modes the client can render.
    pub client_elicitation: Capabilities,
    /// Host tools parsed from libtrogonai capabilities, when allowed.
    pub host_tools_manifest: Option<serde_json::Value>,
    /// Instructions the client sent beside those tools.
    pub host_instructions: String,
}

/// Parses an `initialize` request's params and settles the revision for an
/// arm that answers `methods`.
///
/// `protocolVersion` is required and must fit a `u16`; it is read first,
/// because the rest is written in the shape of the revision offered. Version
/// 1 puts what the client can do in `clientCapabilities`, version 2 in
/// `capabilities`. Every other field is optional and defaults to
/// unsupported. Missing or malformed capabilities are not an error: they
/// just leave every capability at its default of unsupported, matching a
/// client that sent none.
///
/// # Errors
///
/// Returns [`InitializeRefusalError::InvalidParams`] when `params` is absent, is
/// not a JSON object, or its `protocolVersion` is missing, not an integer, or
/// out of a `u16`'s range, and [`InitializeRefusalError::UnsupportedVersion`] when
/// no revision at or below the offer can be settled on.
pub fn parse_initialize_request(
    params: Option<&serde_json::Value>,
    allow_libtrogonai: bool,
    methods: SessionMethods,
) -> Result<InitializeRequest, InitializeRefusalError> {
    let root = params
        .and_then(serde_json::Value::as_object)
        .ok_or(InitializeRefusalError::InvalidParams)?;

    let version = root
        .get("protocolVersion")
        .and_then(serde_json::Value::as_i64)
        .ok_or(InitializeRefusalError::InvalidParams)?;
    let offered = u16::try_from(version).map_err(|_| InitializeRefusalError::InvalidParams)?;

    let mut request = InitializeRequest {
        protocol_version: ProtocolVersion::negotiate(offered, methods)?,
        ..InitializeRequest::default()
    };
    let capabilities = match ProtocolVersion::read_as(offered) {
        ProtocolVersion::V1 => {
            let Some(capabilities) = root.get("clientCapabilities").and_then(serde_json::Value::as_object) else {
                return Ok(request);
            };
            read_v1_client_capabilities(capabilities, &mut request);
            capabilities
        }
        ProtocolVersion::V2 => {
            // Version 2 gives notices no capability, and has no client file
            // or terminal methods to advertise.
            request.client_notices = true;
            let Some(capabilities) = root.get("capabilities").and_then(serde_json::Value::as_object) else {
                return Ok(request);
            };
            capabilities
        }
    };
    request.client_elicitation = parse_acp_capabilities(&serde_json::Value::Object(capabilities.clone()));
    if allow_libtrogonai && let Some(libtrogonai) = trogonai::libtrogonai_capabilities(capabilities) {
        read_libtrogonai_capabilities(libtrogonai, &mut request)?;
    }
    Ok(request)
}

/// What a version 1 `clientCapabilities` says beyond elicitation: the client
/// methods it answers and whether it shows notices.
fn read_v1_client_capabilities(
    capabilities: &serde_json::Map<String, serde_json::Value>,
    request: &mut InitializeRequest,
) {
    if let Some(fs) = capabilities.get("fs").and_then(serde_json::Value::as_object) {
        if let Some(value) = fs.get("readTextFile") {
            request.client_fs_read = value.as_bool().unwrap_or(false);
        }
        if let Some(value) = fs.get("writeTextFile") {
            request.client_fs_write = value.as_bool().unwrap_or(false);
        }
    }
    if let Some(notices) = capabilities
        .get("session")
        .and_then(serde_json::Value::as_object)
        .and_then(|session| session.get("notices"))
    {
        request.client_notices = notices.is_object();
    }
    if let Some(value) = capabilities.get("terminal") {
        request.client_terminal = value.as_bool().unwrap_or(false);
    }
}

/// The host tools and instructions a kernel client puts under `libtrogonai`,
/// which rides in the same place in either revision's capabilities.
fn read_libtrogonai_capabilities(
    libtrogonai: &serde_json::Value,
    request: &mut InitializeRequest,
) -> Result<(), InitializeRefusalError> {
    let libtrogonai = libtrogonai.as_object().ok_or(InitializeRefusalError::InvalidParams)?;
    if let Some(tools) = libtrogonai.get("tools") {
        if !tools.is_array() {
            return Err(InitializeRefusalError::InvalidParams);
        }
        request.host_tools_manifest = Some(tools.clone());
    }
    if let Some(instructions) = libtrogonai.get("instructions") {
        let text = instructions.as_str().ok_or(InitializeRefusalError::InvalidParams)?;
        if text.len() > 64 * 1024 {
            return Err(InitializeRefusalError::InvalidParams);
        }
        request.host_instructions = text.to_owned();
    }
    Ok(())
}

#[cfg(test)]
mod tests;
