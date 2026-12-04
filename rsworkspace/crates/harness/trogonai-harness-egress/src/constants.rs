//! Limits and timeouts shared across the egress proxy.

use std::time::Duration;

/// Largest request body accepted before secret substitution.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Largest upstream response retained before returning it to the guest.
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Concurrent guest proxy connections admitted by one owner.
pub const MAX_CONNECTIONS: usize = 16;
/// Read and write timeout applied to each guest connection.
pub(crate) const IO_TIMEOUT: Duration = Duration::from_secs(15);
/// Largest request header block accepted from the guest.
pub(crate) const MAX_HEADER_BYTES: usize = 32 * 1024;
