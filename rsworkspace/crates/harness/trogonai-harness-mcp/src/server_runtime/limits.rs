//! The bounds a running MCP server is held to, and the counters that tell one
//! generation of a runtime from the next.
//!
//! Every number here is a refusal written down in advance. A server is somebody
//! else's program: it decides how much it sends, how many pages it paginates
//! into, and how many completions it pushes at a waiter. None of that is
//! trusted, so each of them is capped before the first byte arrives rather than
//! after memory has already been spent.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

mod constants;
pub use constants::{
    DEFAULT_MCP_SEARCH_LIMIT, DEFAULT_MCP_SELECTED_SCHEMA_BYTES, EARLY_LEGACY_URL_COMPLETION_TTL_MS,
    MAX_EARLY_LEGACY_URL_COMPLETIONS_PER_WINDOW, MAX_LEGACY_URL_COMPLETION_CANDIDATES,
    MAX_LEGACY_URL_COMPLETION_WINDOWS, MAX_MCP_SEARCH_LIMIT, MAX_MCP_TOOL_TAGS, MAX_PENDING_LEGACY_URL_WAITERS,
    MAX_RESOURCE_READ_CACHE_ENTRIES, MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES, MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES,
    MCP_RESPONSE_FRAME_OVERHEAD_BYTES, MCP_SERVER_INSTRUCTION_SEARCH_BYTES, MCP_SUBSCRIPTION_EVENT_CAP_BYTES,
    MCP_TOOL_DESCRIPTION_SEARCH_BYTES, MCP_TOOL_SCHEMA_SEARCH_BYTES, MISSING_REQUIRED_CLIENT_CAPABILITY_CODE,
};

/// The next generation number a legacy URL runtime will be given.
static NEXT_LEGACY_URL_RUNTIME_GENERATION: AtomicU64 = AtomicU64::new(1);

/// The next generation number a runtime will be given.
static NEXT_RUNTIME_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Hands out the generation number of a runtime that is starting.
///
/// The number is never reused and never zero, which is what makes an authority
/// captured against one runtime fail its check against the next. Zero is
/// excluded in the type because a zero generation is the encoding for "no
/// authority at all", and a runtime that was handed it would be indistinguishable
/// from one that never ran.
pub fn allocate_runtime_generation() -> NonZeroU64 {
    let generation = NEXT_RUNTIME_GENERATION.fetch_add(1, Ordering::Relaxed);
    // The counter starts at one and only grows; it would take 2^64 starts to
    // wrap back to zero.
    NonZeroU64::new(generation).unwrap_or(NonZeroU64::MAX)
}

/// Hands out the generation number of a legacy URL runtime that is starting.
pub fn allocate_legacy_url_runtime_generation() -> NonZeroU64 {
    let generation = NEXT_LEGACY_URL_RUNTIME_GENERATION.fetch_add(1, Ordering::Relaxed);
    // The counter starts at one and only grows; it would take 2^64 starts to
    // wrap back to zero.
    NonZeroU64::new(generation).unwrap_or(NonZeroU64::MAX)
}

#[cfg(test)]
mod tests;
