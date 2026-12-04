use crate::constants::{EXT_SUBJECT_PREFIX, SESSION_AGENT_MARKER, SESSION_CLIENT_MARKER, SESSION_PREFIX};
use crate::ext_method_name::ExtMethodName;
use crate::nats::{AcpStream, StreamAssignment, client_ops};
use crate::session_id::AcpSessionId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalAgentMethod {
    Initialize,
    Authenticate,
    AuthStatus,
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
    /// NATS subject terminal (ADR#0055 projection). Not the body method.
    pub fn wire_method(&self) -> String {
        match self {
            Self::Initialize => "initialize".to_string(),
            Self::Authenticate => "authenticate".to_string(),
            Self::AuthStatus => "auth.status".to_string(),
            Self::Logout => "logout".to_string(),
            Self::SessionNew => "session.new".to_string(),
            Self::SessionList => "session.list".to_string(),
            Self::SessionOptions => "session.options".to_string(),
            Self::ProvidersList => "providers.list".to_string(),
            Self::ProvidersSet => "providers.set".to_string(),
            Self::ProvidersDisable => "providers.disable".to_string(),
            Self::Ext(name) => format!("ext.{}", name.as_str()),
        }
    }

    /// ACP protocol method for the canonical JSON-RPC body (ADR#0056).
    pub fn protocol_method(&self) -> &str {
        match self {
            Self::Initialize => "initialize",
            Self::Authenticate => "authenticate",
            Self::AuthStatus => "auth/status",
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

    fn from_suffix(suffix: &str) -> Option<Self> {
        match suffix {
            "initialize" => Some(Self::Initialize),
            "authenticate" => Some(Self::Authenticate),
            "auth.status" => Some(Self::AuthStatus),
            "logout" => Some(Self::Logout),
            "session.new" => Some(Self::SessionNew),
            "session.list" => Some(Self::SessionList),
            "session.options" => Some(Self::SessionOptions),
            "providers.list" => Some(Self::ProvidersList),
            "providers.set" => Some(Self::ProvidersSet),
            "providers.disable" => Some(Self::ProvidersDisable),
            other => {
                let ext_name = other.strip_prefix("ext.")?;
                Some(Self::Ext(ExtMethodName::new(ext_name).ok()?))
            }
        }
    }
}

impl SessionAgentMethod {
    /// NATS subject terminal (ADR#0055 projection). Not the body method.
    pub fn wire_method(&self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Prompt => "prompt",
            Self::Cancel => "cancel",
            Self::SetMode => "set_mode",
            Self::SetConfigOption => "set_config_option",
            Self::Fork => "fork",
            Self::Resume => "resume",
            Self::Close => "close",
            Self::Delete => "delete",
            Self::SetTitle => "set_title",
            Self::Status => "status",
            Self::Unarchive => "unarchive",
            Self::Archive => "archive",
        }
    }

    /// ACP protocol method for the canonical JSON-RPC body (ADR#0056).
    pub fn protocol_method(&self) -> &'static str {
        match self {
            Self::Load => "session/load",
            Self::Prompt => "session/prompt",
            Self::Cancel => "session/cancel",
            Self::SetMode => "session/set_mode",
            Self::SetConfigOption => "session/set_config_option",
            Self::Fork => "session/fork",
            Self::Resume => "session/resume",
            Self::Close => "session/close",
            Self::Delete => "session/delete",
            Self::SetTitle => "session/set_title",
            Self::Status => "session/status",
            Self::Unarchive => "session/unarchive",
            Self::Archive => "session/archive",
        }
    }

    fn from_suffix(suffix: &str) -> Option<Self> {
        match suffix {
            "load" => Some(Self::Load),
            "prompt" => Some(Self::Prompt),
            "cancel" => Some(Self::Cancel),
            "set_mode" => Some(Self::SetMode),
            "set_config_option" => Some(Self::SetConfigOption),
            "fork" => Some(Self::Fork),
            "resume" => Some(Self::Resume),
            "close" => Some(Self::Close),
            "delete" => Some(Self::Delete),
            "set_title" => Some(Self::SetTitle),
            "status" => Some(Self::Status),
            "unarchive" => Some(Self::Unarchive),
            "archive" => Some(Self::Archive),
            _ => None,
        }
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
    if let Some(parsed) = try_parse_session_agent(subject) {
        return Some(parsed);
    }

    let agent_pos = subject.rfind(".agent.")?;
    let suffix = &subject[agent_pos + ".agent.".len()..];
    let method = GlobalAgentMethod::from_suffix(suffix)?;
    Some(ParsedAgentSubject::Global(method))
}

fn try_parse_session_agent(subject: &str) -> Option<ParsedAgentSubject> {
    for (session_pos, _) in subject.match_indices(SESSION_PREFIX) {
        let after_session = &subject[session_pos + SESSION_PREFIX.len()..];
        if let Some(agent_pos) = after_session.find(SESSION_AGENT_MARKER) {
            let sid = &after_session[..agent_pos];
            if let Ok(session_id) = AcpSessionId::new(sid) {
                let method_suffix = &after_session[agent_pos + SESSION_AGENT_MARKER.len()..];
                if let Some(method) = SessionAgentMethod::from_suffix(method_suffix) {
                    return Some(ParsedAgentSubject::Session { session_id, method });
                }
            }
        }
    }
    None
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

    pub fn from_subject_suffix(suffix: &str) -> Option<Self> {
        match suffix {
            "fs.read_text_file" => Some(Self::FsReadTextFile),
            "fs.write_text_file" => Some(Self::FsWriteTextFile),
            "session.request_permission" => Some(Self::SessionRequestPermission),
            "session.update" => Some(Self::SessionUpdate),
            "terminal.create" => Some(Self::TerminalCreate),
            "terminal.kill" => Some(Self::TerminalKill),
            "terminal.output" => Some(Self::TerminalOutput),
            "terminal.release" => Some(Self::TerminalRelease),
            "terminal.wait_for_exit" => Some(Self::TerminalWaitForExit),
            "elicitation.create" => Some(Self::ElicitationCreate),
            "elicitation.complete" => Some(Self::ElicitationComplete),
            other => {
                let ext_name = other.strip_prefix(EXT_SUBJECT_PREFIX)?;
                ExtMethodName::new(ext_name).ok().map(Self::Ext)
            }
        }
    }
}

#[derive(Debug)]
pub struct ParsedClientSubject {
    pub session_id: AcpSessionId,
    pub method: ClientMethod,
}

pub fn parse_client_subject(subject: &str) -> Option<ParsedClientSubject> {
    for (session_pos, _) in subject.match_indices(SESSION_PREFIX) {
        let after_session = &subject[session_pos + SESSION_PREFIX.len()..];
        if let Some(client_pos) = after_session.find(SESSION_CLIENT_MARKER) {
            let sid = &after_session[..client_pos];
            if let Ok(session_id) = AcpSessionId::new(sid) {
                let method_suffix = &after_session[client_pos + SESSION_CLIENT_MARKER.len()..];
                if let Some(method) = ClientMethod::from_subject_suffix(method_suffix) {
                    return Some(ParsedClientSubject { session_id, method });
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests;
