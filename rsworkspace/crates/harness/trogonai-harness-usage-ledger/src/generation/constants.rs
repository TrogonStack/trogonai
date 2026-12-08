//! Fixed numbers and names this part of the ledger is built around.

use std::time::Duration;

pub(crate) const USER_AGENT: &str = concat!("trogonai/", env!("CARGO_PKG_VERSION"));

pub(crate) const TEAM_HEADER: &str = "x-vercel-ai-gateway-team";

/// What a trace line from this module is filed under.
pub(crate) const TRACE_SCOPE: &str = "gateway";

/// The ceiling on a whole response.
///
/// Reaching it is a failure and not a truncation. A body cut off mid-object
/// would fail to parse, and a parse failure means the generation is written off
/// for good; a lookup that was merely too big has to stay askable.
pub const MAX_RESPONSE_BYTES: usize = 128 * 1024;

/// The [`HttpTransport`] seam carries no per-request deadline, so this is the
/// number a host applies rather than one this module enforces.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);
