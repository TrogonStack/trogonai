//! Which ACP method a subject carries. A subject terminal is the dotted
//! projection of the method's protocol name (ADR#0055), except extensions,
//! whose terminal is `ext.{name}`.

use crate::acp_prefix::AcpPrefix;
use crate::constants::{EXT_SUBJECT_PREFIX, SESSION_AGENT_MARKER, SESSION_CLIENT_MARKER, SESSION_PREFIX};
use crate::ext_method_name::ExtMethodName;
use crate::nats::{AcpStream, StreamAssignment, client_ops, commands, global};
use crate::session_id::AcpSessionId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalAgentMethod {
    Initialize,
    Authenticate,
    AuthStatus,
    QuotaStatus,
    Logout,
    SessionNew,
    SessionList,
    SessionOptions,
    ProvidersList,
    ProvidersSet,
    ProvidersDisable,
    Ext(ExtMethodName),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionAgentMethod {
    Load,
    Prompt,
    Cancel,
    SetMode,
    SetConfigOption,
    Fork,
    Resume,
    Close,
    Delete,
    Archive,
    Unarchive,
    Status,
    SetTitle,
}

impl GlobalAgentMethod {
    const NAMED: [Self; 11] = [
        Self::Initialize,
        Self::Authenticate,
        Self::AuthStatus,
        Self::QuotaStatus,
        Self::Logout,
        Self::SessionNew,
        Self::SessionList,
        Self::SessionOptions,
        Self::ProvidersList,
        Self::ProvidersSet,
        Self::ProvidersDisable,
    ];

    /// NATS subject terminal (ADR#0055 projection). Not the body method.
    pub fn wire_method(&self) -> String {
        match self {
            Self::Ext(name) => format!("{EXT_SUBJECT_PREFIX}{}", name.as_str()),
            named => named.terminal().to_owned(),
        }
    }

    /// The subject terminal of a named method: its protocol method, dotted.
    fn terminal(&self) -> &'static str {
        match self {
            Self::Initialize => "initialize",
            Self::Authenticate => "authenticate",
            Self::AuthStatus => "auth.status",
            Self::QuotaStatus => "quota.status",
            Self::Logout => "logout",
            Self::SessionNew => "session.new",
            Self::SessionList => "session.list",
            Self::SessionOptions => "session.options",
            Self::ProvidersList => "providers.list",
            Self::ProvidersSet => "providers.set",
            Self::ProvidersDisable => "providers.disable",
            Self::Ext(_) => EXT_SUBJECT_PREFIX,
        }
    }

    /// ACP protocol method for the canonical JSON-RPC body (ADR#0056).
    pub fn protocol_method(&self) -> &str {
        match self {
            Self::Initialize => "initialize",
            Self::Authenticate => "authenticate",
            Self::AuthStatus => "auth/status",
            Self::QuotaStatus => "quota/status",
            Self::Logout => "logout",
            Self::SessionNew => "session/new",
            Self::SessionList => "session/list",
            Self::SessionOptions => "session/options",
            Self::ProvidersList => "providers/list",
            Self::ProvidersSet => "providers/set",
            Self::ProvidersDisable => "providers/disable",
            Self::Ext(name) => name.protocol_method(),
        }
    }

    /// This method's subject. The [`global`](crate::nats::global) subject types format the same.
    pub fn subject(&self, prefix: &AcpPrefix) -> String {
        match self {
            Self::Initialize => global::InitializeSubject::new(prefix).to_string(),
            Self::Authenticate => global::AuthenticateSubject::new(prefix).to_string(),
            Self::AuthStatus => global::AuthStatusSubject::new(prefix).to_string(),
            Self::QuotaStatus => global::QuotaStatusSubject::new(prefix).to_string(),
            Self::Logout => global::LogoutSubject::new(prefix).to_string(),
            Self::SessionNew => global::SessionNewSubject::new(prefix).to_string(),
            Self::SessionList => global::SessionListSubject::new(prefix).to_string(),
            Self::SessionOptions => global::SessionOptionsSubject::new(prefix).to_string(),
            Self::ProvidersList => global::ProvidersListSubject::new(prefix).to_string(),
            Self::ProvidersSet => global::ProvidersSetSubject::new(prefix).to_string(),
            Self::ProvidersDisable => global::ProvidersDisableSubject::new(prefix).to_string(),
            Self::Ext(name) => global::ExtSubject::new(prefix, name).to_string(),
        }
    }

    fn from_suffix(suffix: &str) -> Option<Self> {
        match suffix.strip_prefix(EXT_SUBJECT_PREFIX) {
            Some(name) => ExtMethodName::new(name).ok().map(Self::Ext),
            None => Self::NAMED.into_iter().find(|method| method.terminal() == suffix),
        }
    }
}

impl SessionAgentMethod {
    const ALL: [Self; 13] = [
        Self::Load,
        Self::Prompt,
        Self::Cancel,
        Self::SetMode,
        Self::SetConfigOption,
        Self::Fork,
        Self::Resume,
        Self::Close,
        Self::Delete,
        Self::Archive,
        Self::Unarchive,
        Self::Status,
        Self::SetTitle,
    ];

    /// The subject terminal (ADR#0055 projection) and the ACP protocol method
    /// for the canonical JSON-RPC body (ADR#0056).
    fn names(&self) -> (&'static str, &'static str) {
        match self {
            Self::Load => ("load", "session/load"),
            Self::Prompt => ("prompt", "session/prompt"),
            Self::Cancel => ("cancel", "session/cancel"),
            Self::SetMode => ("set_mode", "session/set_mode"),
            Self::SetConfigOption => ("set_config_option", "session/set_config_option"),
            Self::Fork => ("fork", "session/fork"),
            Self::Resume => ("resume", "session/resume"),
            Self::Close => ("close", "session/close"),
            Self::Delete => ("delete", "session/delete"),
            Self::SetTitle => ("set_title", "session/set_title"),
            Self::Status => ("status", "session/status"),
            Self::Unarchive => ("unarchive", "session/unarchive"),
            Self::Archive => ("archive", "session/archive"),
        }
    }

    /// NATS subject terminal (ADR#0055 projection). Not the body method.
    pub fn wire_method(&self) -> &'static str {
        self.names().0
    }

    /// ACP protocol method for the canonical JSON-RPC body (ADR#0056).
    pub fn protocol_method(&self) -> &'static str {
        self.names().1
    }

    /// The command's subject for `session_id`, the one its
    /// [`commands`](crate::nats::commands) subject type formats.
    pub fn subject(&self, prefix: &AcpPrefix, session_id: &AcpSessionId) -> String {
        match self {
            Self::Load => commands::LoadSubject::new(prefix, session_id).to_string(),
            Self::Prompt => commands::PromptSubject::new(prefix, session_id).to_string(),
            Self::Cancel => commands::CancelSubject::new(prefix, session_id).to_string(),
            Self::SetMode => commands::SetModeSubject::new(prefix, session_id).to_string(),
            Self::SetConfigOption => commands::SetConfigOptionSubject::new(prefix, session_id).to_string(),
            Self::Fork => commands::ForkSubject::new(prefix, session_id).to_string(),
            Self::Resume => commands::ResumeSubject::new(prefix, session_id).to_string(),
            Self::Close => commands::CloseSubject::new(prefix, session_id).to_string(),
            Self::Delete => commands::DeleteSubject::new(prefix, session_id).to_string(),
            Self::Archive => commands::ArchiveSubject::new(prefix, session_id).to_string(),
            Self::Unarchive => commands::UnarchiveSubject::new(prefix, session_id).to_string(),
            Self::Status => commands::StatusSubject::new(prefix, session_id).to_string(),
            Self::SetTitle => commands::SetTitleSubject::new(prefix, session_id).to_string(),
        }
    }

    fn from_suffix(suffix: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.wire_method() == suffix)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ParsedAgentSubject {
    Global(GlobalAgentMethod),
    Session {
        session_id: AcpSessionId,
        method: SessionAgentMethod,
    },
}

pub fn parse_agent_subject(subject: &str) -> Option<ParsedAgentSubject> {
    if let Some((session_id, method)) = parse_session(subject, SESSION_AGENT_MARKER, SessionAgentMethod::from_suffix) {
        return Some(ParsedAgentSubject::Session { session_id, method });
    }
    let agent_pos = subject.rfind(SESSION_AGENT_MARKER)?;
    GlobalAgentMethod::from_suffix(&subject[agent_pos + SESSION_AGENT_MARKER.len()..]).map(ParsedAgentSubject::Global)
}

/// The first `.session.{id}{marker}{suffix}` in `subject` whose `id` is a
/// valid session id and whose `suffix` parses.
fn parse_session<M>(subject: &str, marker: &str, parse: impl Fn(&str) -> Option<M>) -> Option<(AcpSessionId, M)> {
    subject.match_indices(SESSION_PREFIX).find_map(|(session_pos, _)| {
        let (session_id, suffix) = subject[session_pos + SESSION_PREFIX.len()..].split_once(marker)?;
        Some((AcpSessionId::new(session_id).ok()?, parse(suffix)?))
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientMethod {
    FsReadTextFile,
    FsWriteTextFile,
    SessionRequestPermission,
    SessionUpdate,
    TerminalCreate,
    TerminalKill,
    TerminalOutput,
    TerminalRelease,
    TerminalWaitForExit,
    ElicitationCreate,
    ElicitationComplete,
    Ext(ExtMethodName),
}

impl ClientMethod {
    const NAMED: [Self; 11] = [
        Self::FsReadTextFile,
        Self::FsWriteTextFile,
        Self::SessionRequestPermission,
        Self::SessionUpdate,
        Self::TerminalCreate,
        Self::TerminalKill,
        Self::TerminalOutput,
        Self::TerminalRelease,
        Self::TerminalWaitForExit,
        Self::ElicitationCreate,
        Self::ElicitationComplete,
    ];

    /// ACP protocol method for the canonical JSON-RPC body (ADR#0056).
    ///
    /// Subject terminals are the dotted projection of this string, except
    /// [`Self::Ext`], whose subject is `ext.{name}` with the same stored name.
    pub fn protocol_method(&self) -> &str {
        match self {
            Self::FsReadTextFile => "fs/read_text_file",
            Self::FsWriteTextFile => "fs/write_text_file",
            Self::SessionRequestPermission => "session/request_permission",
            Self::SessionUpdate => "session/update",
            Self::TerminalCreate => "terminal/create",
            Self::TerminalKill => "terminal/kill",
            Self::TerminalOutput => "terminal/output",
            Self::TerminalRelease => "terminal/release",
            Self::TerminalWaitForExit => "terminal/wait_for_exit",
            Self::ElicitationCreate => "elicitation/create",
            Self::ElicitationComplete => "elicitation/complete",
            Self::Ext(name) => name.protocol_method(),
        }
    }

    /// Whether a message for this method is a notification: it expects no answer,
    /// so the client proxy delivers it in arrival order instead of concurrently.
    ///
    /// Ext methods are notifications exactly when sent without a reply subject.
    pub fn is_notification(&self, has_reply: bool) -> bool {
        match self {
            Self::SessionUpdate | Self::ElicitationComplete => true,
            Self::Ext(_) => !has_reply,
            Self::FsReadTextFile
            | Self::FsWriteTextFile
            | Self::SessionRequestPermission
            | Self::TerminalCreate
            | Self::TerminalKill
            | Self::TerminalOutput
            | Self::TerminalRelease
            | Self::TerminalWaitForExit
            | Self::ElicitationCreate => false,
        }
    }

    /// The stream that stores this method's messages: the one its subject's
    /// [`StreamAssignment`] names. A stored method reaches the client from
    /// that stream, not core NATS.
    pub fn stream(&self) -> Option<AcpStream> {
        match self {
            Self::FsReadTextFile => client_ops::FsReadTextFileSubject::STREAM,
            Self::FsWriteTextFile => client_ops::FsWriteTextFileSubject::STREAM,
            Self::SessionRequestPermission => client_ops::SessionRequestPermissionSubject::STREAM,
            Self::SessionUpdate => client_ops::SessionUpdateSubject::STREAM,
            Self::TerminalCreate => client_ops::TerminalCreateSubject::STREAM,
            Self::TerminalKill => client_ops::TerminalKillSubject::STREAM,
            Self::TerminalOutput => client_ops::TerminalOutputSubject::STREAM,
            Self::TerminalRelease => client_ops::TerminalReleaseSubject::STREAM,
            Self::TerminalWaitForExit => client_ops::TerminalWaitForExitSubject::STREAM,
            Self::ElicitationCreate => client_ops::ElicitationCreateSubject::STREAM,
            Self::ElicitationComplete => client_ops::ElicitationCompleteSubject::STREAM,
            Self::Ext(_) => client_ops::ExtSubject::STREAM,
        }
    }

    /// This method's subject for `session_id`: the dotted protocol method, or
    /// `ext.{name}`. The [`client_ops`] subject types format the same.
    pub fn subject(&self, prefix: &AcpPrefix, session_id: &AcpSessionId) -> String {
        match self {
            Self::FsReadTextFile => client_ops::FsReadTextFileSubject::new(prefix, session_id).to_string(),
            Self::FsWriteTextFile => client_ops::FsWriteTextFileSubject::new(prefix, session_id).to_string(),
            Self::SessionRequestPermission => {
                client_ops::SessionRequestPermissionSubject::new(prefix, session_id).to_string()
            }
            Self::SessionUpdate => client_ops::SessionUpdateSubject::new(prefix, session_id).to_string(),
            Self::TerminalCreate => client_ops::TerminalCreateSubject::new(prefix, session_id).to_string(),
            Self::TerminalKill => client_ops::TerminalKillSubject::new(prefix, session_id).to_string(),
            Self::TerminalOutput => client_ops::TerminalOutputSubject::new(prefix, session_id).to_string(),
            Self::TerminalRelease => client_ops::TerminalReleaseSubject::new(prefix, session_id).to_string(),
            Self::TerminalWaitForExit => client_ops::TerminalWaitForExitSubject::new(prefix, session_id).to_string(),
            Self::ElicitationCreate => client_ops::ElicitationCreateSubject::new(prefix, session_id).to_string(),
            Self::ElicitationComplete => client_ops::ElicitationCompleteSubject::new(prefix, session_id).to_string(),
            Self::Ext(name) => client_ops::ExtSubject::new(prefix, session_id, name).to_string(),
        }
    }

    /// The subject terminal: the protocol method, dotted; for an extension,
    /// the `ext.` its name follows.
    fn terminal(&self) -> &'static str {
        match self {
            Self::FsReadTextFile => "fs.read_text_file",
            Self::FsWriteTextFile => "fs.write_text_file",
            Self::SessionRequestPermission => "session.request_permission",
            Self::SessionUpdate => "session.update",
            Self::TerminalCreate => "terminal.create",
            Self::TerminalKill => "terminal.kill",
            Self::TerminalOutput => "terminal.output",
            Self::TerminalRelease => "terminal.release",
            Self::TerminalWaitForExit => "terminal.wait_for_exit",
            Self::ElicitationCreate => "elicitation.create",
            Self::ElicitationComplete => "elicitation.complete",
            Self::Ext(_) => EXT_SUBJECT_PREFIX,
        }
    }

    pub fn from_subject_suffix(suffix: &str) -> Option<Self> {
        match suffix.strip_prefix(EXT_SUBJECT_PREFIX) {
            Some(name) => ExtMethodName::new(name).ok().map(Self::Ext),
            None => Self::NAMED.into_iter().find(|method| method.terminal() == suffix),
        }
    }
}

#[derive(Debug)]
pub struct ParsedClientSubject {
    pub session_id: AcpSessionId,
    pub method: ClientMethod,
}

pub fn parse_client_subject(subject: &str) -> Option<ParsedClientSubject> {
    parse_session(subject, SESSION_CLIENT_MARKER, ClientMethod::from_subject_suffix)
        .map(|(session_id, method)| ParsedClientSubject { session_id, method })
}

#[cfg(test)]
mod tests;
