//! Constants of background MCP authentication.

/// How many authorization URLs can wait for the UI thread to take them. An
/// attempt announces one URL per browser launch, so its worker never waits on
/// a full channel.
pub(super) const ANNOUNCEMENT_CHANNEL_CAPACITY: usize = 1024;
