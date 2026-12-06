pub mod jsonrpc;
pub mod parsing;
mod subjects;

use agent_client_protocol::v1::schema::SessionId;
use serde::{Deserialize, Serialize};

pub use parsing::{
    ClientMethod, GlobalAgentMethod, ParsedAgentSubject, ParsedClientSubject, SessionAgentMethod, parse_agent_subject,
    parse_client_subject,
};
pub(crate) use subjects::AcpSubjectNamespace;
pub use subjects::{
    AcpStream, StreamAssignment, client_ops, commands, global, responses, retired_stream_names, subscriptions,
};
pub use trogon_nats::{
    FlushClient, FlushPolicy, NatsError, PublishClient, PublishOptions, RequestClient, RetryPolicy, SubscribeClient,
    client, connect, headers_with_trace_context,
};

/// Published by the bridge after successfully sending a `session/new` or
/// `session/load` response to the client. This signals the backend that
/// it can now safely send notifications, ensuring proper message ordering.
///
/// See the upstream RFD: <https://github.com/agentclientprotocol/agent-client-protocol/pull/419>
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtSessionReady {
    pub session_id: SessionId,
}

impl ExtSessionReady {
    pub fn new(session_id: SessionId) -> Self {
        Self { session_id }
    }
}
