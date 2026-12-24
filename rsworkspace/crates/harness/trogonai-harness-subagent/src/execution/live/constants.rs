/// The most bytes of streamed text a live turn holds before truncating.
pub const MAX_LIVE_PRESENTATION_BYTES: usize = 64 * 1024;

/// The most tool activity entries a live turn holds before truncating.
pub const MAX_LIVE_TOOL_ACTIVITY: usize = 32;

/// The most bytes of a tool's name a live turn keeps of any one entry.
pub const MAX_LIVE_TOOL_NAME_BYTES: usize = 128;

/// The most worker events a live turn holds before truncating.
pub const MAX_LIVE_PRESENTATION_EVENTS: usize = 256;

/// The most bytes of worker events, combined, a live turn holds before
/// truncating.
pub const MAX_LIVE_PRESENTATION_EVENT_BYTES: usize = 128 * 1024;
