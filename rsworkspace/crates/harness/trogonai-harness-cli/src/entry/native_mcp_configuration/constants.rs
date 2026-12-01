//! Constants for the `entry::native_mcp_configuration` module.

/// How many results the background configuration read's channel can hold; the read sends exactly one.
pub(super) const READ_RESULT_CHANNEL_CAPACITY: usize = 1024;
