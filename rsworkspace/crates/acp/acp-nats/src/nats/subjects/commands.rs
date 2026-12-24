//! Client -> agent session commands, stored in `COMMANDS`. `session/cancel`
//! is published; the bridge sends the rest by
//! [`SessionAgentMethod`](crate::nats::SessionAgentMethod).

use super::{AcpPrefix, AcpStream, StreamAssignment};
use crate::session_id::AcpSessionId;

subjects! {
    PromptSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.prompt", Some(AcpStream::Commands);
    CancelSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.cancel", Some(AcpStream::Commands);
    LoadSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.load", Some(AcpStream::Commands);
    SetModeSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.set_mode", Some(AcpStream::Commands);
    SetConfigOptionSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.set_config_option", Some(AcpStream::Commands);
    ForkSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.fork", Some(AcpStream::Commands);
    ResumeSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.resume", Some(AcpStream::Commands);
    CloseSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.close", Some(AcpStream::Commands);
    DeleteSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.delete", Some(AcpStream::Commands);
    ArchiveSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.archive", Some(AcpStream::Commands);
    UnarchiveSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.unarchive", Some(AcpStream::Commands);
    StatusSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.status", Some(AcpStream::Commands);
    SetTitleSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.set_title", Some(AcpStream::Commands);
}
