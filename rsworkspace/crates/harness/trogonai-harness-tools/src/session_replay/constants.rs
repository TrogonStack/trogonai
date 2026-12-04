use trogonai_harness_session::child_store::ManagedChildKind;

pub(super) const KIND: ManagedChildKind = ManagedChildKind::CommandArtifacts;

/// What every spool's name starts with: `read_tool_result` knows a command's
/// saved output by it.
pub(crate) const NAME_PREFIX: &str = "command-replay-";

pub(super) const NONCE_BYTES: usize = 16;
