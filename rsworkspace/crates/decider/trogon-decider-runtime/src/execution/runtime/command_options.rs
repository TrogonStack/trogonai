use crate::{CommandId, CommandPrincipal, Headers, StreamPosition};

#[doc(hidden)]
#[derive(Default)]
pub struct CommandOptions {
    pub(super) headers: Headers,
    pub(super) command_id: Option<CommandId>,
    pub(super) principal: Option<CommandPrincipal>,
    pub(super) expected_revision: Option<StreamPosition>,
    pub(super) expect_empty: bool,
}
