//! Constants for the `ask::mcp_reload` module.

/// How many retired servers one retirement channel can hold; each channel is sent exactly one.
pub(super) const RETIREMENT_CHANNEL_CAPACITY: usize = 1024;
