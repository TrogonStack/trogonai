//! Wildcards for subscriptions. No stream captures them.

use super::{AcpPrefix, AcpStream, StreamAssignment};
use crate::session_id::AcpSessionId;

subjects! {
    GlobalAllSubject() = "{}.v1.global.agent.>", None;
    AllSessionSubject() = "{}.v1.session.>", None;
    AllAgentSubject() = "{}.v1.session.*.agent.>", None;
    AllAgentExtSubject() = "{}.v1.session.*.agent.ext.>", None;
    AllClientSubject() = "{}.v1.session.*.client.>", None;
    PromptWildcardSubject() = "{}.v1.session.*.agent.prompt", None;
    OneSessionSubject(session_id: AcpSessionId) = "{}.v1.session.{}.>", None;
    OneAgentSubject(session_id: AcpSessionId) = "{}.v1.session.{}.agent.>", None;
    OneClientSubject(session_id: AcpSessionId) = "{}.v1.session.{}.client.>", None;
}
