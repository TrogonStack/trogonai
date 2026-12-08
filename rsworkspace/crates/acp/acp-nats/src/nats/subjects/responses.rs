//! Agent -> bridge answers and signals, stored in `RESPONSES`.
//!
//! [`ResponseSubject`] is scoped to the session, not the request (ADR#0055):
//! requests within a session are told apart by the JSON-RPC `id`, projected
//! to `Jsonrpc-Id`, which the bridge mints per request.

use super::{AcpPrefix, AcpStream, StreamAssignment};
use crate::session_id::AcpSessionId;

subjects! {
    ResponseSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.response", Some(AcpStream::Responses);
    ExtReadySubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.ext.ready", Some(AcpStream::Responses);
    CancelledSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.cancelled", Some(AcpStream::Responses);
}
