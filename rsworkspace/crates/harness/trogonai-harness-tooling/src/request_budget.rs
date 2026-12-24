//! Whether the question put to a search worker fits the room it has.
//!
//! A total that cannot be added up is over the limit rather than under it,
//! which is the answer that keeps a machine with an implausible request from
//! sending it.

use crate::web_search_contract::Request;

/// Whether `request` and `overhead_bytes` of provider wrapping fit `max_bytes`.
#[must_use]
pub fn search_worker_input_fits(overhead_bytes: usize, request: &Request, max_bytes: usize) -> bool {
    let Some(total) = counted_bytes(overhead_bytes, request) else {
        return false;
    };
    total <= max_bytes
}

/// What the request adds up to, or `None` when it cannot be added up.
fn counted_bytes(overhead_bytes: usize, request: &Request) -> Option<usize> {
    let mut total = overhead_bytes.checked_add(request.query.len())?;
    for domain in request.allowed_domains.iter().chain(&request.blocked_domains) {
        total = total.checked_add(domain.len())?;
    }
    Some(total)
}

#[cfg(test)]
mod tests;
