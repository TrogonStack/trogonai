//! Agent -> bridge calls into the client. Only the notifications are stored
//! (in `CLIENT_OPS`); the requests, and extension calls, which share a subject
//! with extension notifications, stay core so no stream answers a request
//! first. An extension's method name is the subject's last token, exactly as
//! the agent sent it.

use super::{AcpPrefix, AcpStream, StreamAssignment};
use crate::ext_method_name::ExtMethodName;
use crate::session_id::AcpSessionId;

subjects! {
    SessionUpdateSubject(session_id: AcpSessionId) = "{}.v1.session.{}.client.session.update", Some(AcpStream::ClientOps);
    ElicitationCompleteSubject(session_id: AcpSessionId) = "{}.v1.session.{}.client.elicitation.complete", Some(AcpStream::ClientOps);
    SessionRequestPermissionSubject(session_id: AcpSessionId) = "{}.v1.session.{}.client.session.request_permission", None;
    FsReadTextFileSubject(session_id: AcpSessionId) = "{}.v1.session.{}.client.fs.read_text_file", None;
    FsWriteTextFileSubject(session_id: AcpSessionId) = "{}.v1.session.{}.client.fs.write_text_file", None;
    ElicitationCreateSubject(session_id: AcpSessionId) = "{}.v1.session.{}.client.elicitation.create", None;
    TerminalCreateSubject(session_id: AcpSessionId) = "{}.v1.session.{}.client.terminal.create", None;
    TerminalKillSubject(session_id: AcpSessionId) = "{}.v1.session.{}.client.terminal.kill", None;
    TerminalOutputSubject(session_id: AcpSessionId) = "{}.v1.session.{}.client.terminal.output", None;
    TerminalReleaseSubject(session_id: AcpSessionId) = "{}.v1.session.{}.client.terminal.release", None;
    TerminalWaitForExitSubject(session_id: AcpSessionId) = "{}.v1.session.{}.client.terminal.wait_for_exit", None;
    ExtSubject(session_id: AcpSessionId, method: ExtMethodName) = "{}.v1.session.{}.client.ext.{}", None;
}
