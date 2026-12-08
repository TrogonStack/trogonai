//! The question a client is asked before a tool call runs, and the choices it
//! is offered, before any revision spells them.

use trogonai_harness_types::{SessionId, ToolCallId};

use crate::wire::ToolCallKind;

/// One choice offered on a `session/request_permission` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionOption {
    /// Allow this call, and ask again next time.
    AllowOnce,
    /// Allow this call, and every like it for the rest of the session.
    AllowAlways,
    /// Refuse this call.
    RejectOnce,
}

impl PermissionOption {
    /// The three choices, in the order a client is offered them.
    pub const OFFERED: [Self; 3] = [Self::AllowOnce, Self::AllowAlways, Self::RejectOnce];

    /// What the client sends back to name this choice.
    #[must_use]
    pub const fn option_id(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow_once",
            Self::AllowAlways => "allow_always",
            Self::RejectOnce => "reject_once",
        }
    }

    /// What a person reads on the button.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AllowOnce => "Allow once",
            Self::AllowAlways => "Allow for this session",
            Self::RejectOnce => "Reject",
        }
    }

    /// Which of the protocol's own kinds this choice is.
    ///
    /// It reads the same as [`Self::option_id`] because the runtime named its options
    /// after the vocabulary rather than beside it; the two stay separate
    /// methods because the client reads them as separate fields.
    #[must_use]
    pub const fn kind(self) -> &'static str {
        self.option_id()
    }
}

/// One tool call, as the question a person is asked about it.
#[derive(Debug, Clone, Copy)]
pub struct PermissionPrompt<'prompt> {
    /// The session the call belongs to.
    pub session_id: &'prompt SessionId,
    /// The call, under the identifier it was announced with.
    pub tool_call_id: &'prompt ToolCallId,
    /// What the call is, in the words a person is shown.
    pub title: &'prompt str,
    /// Which icon the client draws beside it.
    pub kind: ToolCallKind,
    /// The call's arguments, exactly as the model wrote them.
    pub raw_input_json: &'prompt str,
    /// What else a person should read before answering, such as the programs
    /// the repository's git config makes a command run.
    pub content_text: Option<&'prompt str>,
    /// The delegating call, when a child session is the one asking.
    pub parent_tool_call_id: Option<&'prompt ToolCallId>,
}

#[cfg(test)]
mod tests;
