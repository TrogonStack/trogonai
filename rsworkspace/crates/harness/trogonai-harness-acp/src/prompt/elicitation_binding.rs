//! What an elicitation answer has to match to be this turn's answer.
//!
//! The distinction the two carry is which generations they read. The expected
//! binding takes every generation from the origin: it describes the world as
//! it stood when the question went out. The answer binding takes them from the
//! server's current identity witness, falling back to the origin's when no
//! server is there to witness anything, so an answer that arrives after the
//! server was replaced is compared against the replacement and rejected.

use trogonai_harness_mcp::call_result::InputOrigin;
use trogonai_harness_mcp::elicitation::{AnswerBinding, Binding, Scope};
use trogonai_harness_mcp::runtime::InputIdentityWitness;
use trogonai_harness_types::{SessionId, ToolCallId};

/// The ACP session and tool call an elicitation was raised under.
#[derive(Debug, Clone, Copy)]
pub struct AcpElicitationScope<'scope> {
    /// The session the question was raised in.
    pub session_id: &'scope SessionId,
    /// The tool call it was raised from the middle of.
    pub tool_call_id: &'scope ToolCallId,
}

impl<'scope> AcpElicitationScope<'scope> {
    /// Scopes a question to `session_id` and `tool_call_id`.
    #[must_use]
    pub const fn new(session_id: &'scope SessionId, tool_call_id: &'scope ToolCallId) -> Self {
        Self {
            session_id,
            tool_call_id,
        }
    }

    fn scope(self) -> Scope<'scope> {
        Scope::AcpSession {
            session_id: self.session_id.as_str(),
            tool_call_id: Some(self.tool_call_id.as_str()),
        }
    }

    /// What an answer to a question raised from `origin` has to match.
    #[must_use]
    pub fn expected<'origin>(self, origin: &InputOrigin<'origin>) -> Binding<'scope>
    where
        'origin: 'scope,
    {
        Binding {
            server_name: origin.server_name,
            scope: self.scope(),
            runtime_generation: origin.runtime_generation,
            connection_generation: origin.connection_generation,
            client_generation: origin.client_generation,
            catalog_generation: origin.catalog_generation,
            request_generation: origin.request_generation,
            auth_generation: origin.auth_generation,
            user_identity: None,
            deadline_ms: origin.deadline_ms,
        }
    }

    /// What the answer that arrived actually claims.
    ///
    /// `witness` is the server's identity as it stands now; without one the
    /// origin's own generations stand in, which is the same comparison the
    /// expected binding makes and so always matches on those counters.
    #[must_use]
    pub fn answered<'origin>(
        self,
        origin: &InputOrigin<'origin>,
        witness: Option<InputIdentityWitness>,
    ) -> AnswerBinding<'scope>
    where
        'origin: 'scope,
    {
        let current = witness.unwrap_or(InputIdentityWitness {
            runtime_generation: origin.runtime_generation,
            connection_generation: origin.connection_generation,
            client_generation: origin.client_generation,
            catalog_generation: origin.catalog_generation,
            auth_generation: origin.auth_generation,
        });

        AnswerBinding {
            server_name: origin.server_name,
            scope: self.scope(),
            runtime_generation: current.runtime_generation,
            connection_generation: current.connection_generation,
            client_generation: current.client_generation,
            catalog_generation: current.catalog_generation,
            request_generation: origin.request_generation,
            auth_generation: current.auth_generation,
            user_identity: None,
        }
    }
}

#[cfg(test)]
mod tests;
