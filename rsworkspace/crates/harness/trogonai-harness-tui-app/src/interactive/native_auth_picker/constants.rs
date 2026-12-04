//! Constants of the native auth picker.

/// How many sign-in events can wait for the picker to drain them. A sign-in
/// reports only a handful, so its worker never waits on a full channel.
pub(super) const LOGIN_EVENT_CHANNEL_CAPACITY: usize = 1024;

/// How many credential inventory results can wait to be taken. The worker
/// sends exactly one.
pub(super) const INVENTORY_CHANNEL_CAPACITY: usize = 1024;
