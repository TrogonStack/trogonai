//! Limits on what a live, uncommitted turn is allowed to hold in memory.

mod constants;

pub use constants::{
    MAX_LIVE_PRESENTATION_BYTES, MAX_LIVE_PRESENTATION_EVENT_BYTES, MAX_LIVE_PRESENTATION_EVENTS,
    MAX_LIVE_TOOL_ACTIVITY, MAX_LIVE_TOOL_NAME_BYTES,
};
