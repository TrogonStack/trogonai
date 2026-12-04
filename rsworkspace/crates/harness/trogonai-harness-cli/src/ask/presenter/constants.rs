//! Constants for the `ask::presenter` module.

/// How many consecutive trailing newlines [`RawPresenter`] still tracks once
/// it has seen at least this many; matches `writeRawAssistantBytes`'s own
/// `@min(2, ..)` clamp.
pub(super) const MAX_TRACKED_TRAILING_NEWLINES: u8 = 2;
