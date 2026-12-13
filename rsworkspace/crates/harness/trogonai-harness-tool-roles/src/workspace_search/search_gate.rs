//! How many host searches may walk the workspace at once.
//!
//! A search walk opens directories and files as it goes, so searches running
//! side by side share the process's descriptor ceiling. A grep asked for
//! context also keeps each matching file open until it has read the context
//! around its matches, so it can hold one descriptor per matching file. Out of
//! descriptors, a search fails rather than answer from part of the tree
//! (#2561). So the gate counts each search by the descriptors it may hold and
//! admits as many as the soft limit has room for: plain walks side by side, a
//! grep that keeps its files open alone when the limit is low.
//!
//! Before sizing itself the gate raises the soft limit towards the hard one,
//! as the terminal host does at start, so a host started with a low soft limit
//! (a macOS app launched from the Finder gets 256) still fits a grep that keeps
//! its matched files open.

use std::sync::OnceLock;

use tokio::sync::{Semaphore, SemaphorePermit};
use trogonai_harness_host::{FileDescriptorBudget, FileDescriptorLimit, FileDescriptorLimitError};
use trogonai_harness_host_native::NativeFileDescriptorLimit;

mod constants;
use constants::{
    DESCRIPTORS_KEPT_FREE, DESCRIPTORS_PER_KEEPING_GREP, DESCRIPTORS_PER_WALK, MOST_DESCRIPTORS, WANTED_SOFT_LIMIT,
};

/// How many descriptors searches may hold at once under `budget`.
///
/// A host that cannot report its ceiling (no such notion, or it refused) gets
/// the most, as it did before this gate.
pub(super) fn descriptors_for_searches(budget: Result<FileDescriptorBudget, FileDescriptorLimitError>) -> u32 {
    let room = match budget {
        Ok(budget) => budget.current().saturating_sub(DESCRIPTORS_KEPT_FREE),
        Err(_) => MOST_DESCRIPTORS,
    };
    u32::try_from(room.clamp(DESCRIPTORS_PER_WALK.into(), MOST_DESCRIPTORS)).unwrap_or(DESCRIPTORS_PER_WALK)
}

/// The soft limit to ask for under `budget`, when it is worth asking: never
/// above the hard limit, and never lower than what is already in force.
pub(super) fn raised_soft_limit(budget: FileDescriptorBudget) -> Option<u64> {
    let target = WANTED_SOFT_LIMIT.min(budget.maximum());
    (budget.current() < target).then_some(target)
}

/// Raises the soft limit as far as [`raised_soft_limit`] asks and reads back
/// what is in force. A refused raise leaves the limit as it was.
fn raise_soft_limit(limits: &dyn FileDescriptorLimit) -> Result<FileDescriptorBudget, FileDescriptorLimitError> {
    let budget = limits.budget()?;
    match raised_soft_limit(budget) {
        Some(target) if limits.raise_to(target).is_ok() => limits.budget(),
        _ => Ok(budget),
    }
}

/// The descriptors one search is counted as holding out of `room`. A search
/// never counts as more than the whole room, so it can always run alone.
pub(super) fn search_cost(room: u32, keeps_matched_files: bool) -> u32 {
    let cost = if keeps_matched_files {
        DESCRIPTORS_PER_KEEPING_GREP
    } else {
        DESCRIPTORS_PER_WALK
    };
    cost.min(room)
}

/// Waits for room to run one search; the search may walk while the permit is
/// held, so hold it until the walk itself has ended. The gate is never
/// closed, so this is `None` only in name.
pub(super) async fn admit(keeps_matched_files: bool) -> Option<SemaphorePermit<'static>> {
    let (gate, room) = gate();
    gate.acquire_many(search_cost(*room, keeps_matched_files)).await.ok()
}

/// The process's gate and the room it was sized with.
fn gate() -> &'static (Semaphore, u32) {
    static GATE: OnceLock<(Semaphore, u32)> = OnceLock::new();
    GATE.get_or_init(|| {
        let room = descriptors_for_searches(raise_soft_limit(&NativeFileDescriptorLimit::new()));
        (Semaphore::new(room as usize), room)
    })
}

/// Takes the whole gate, so every search waits until the permit drops.
#[cfg(test)]
pub(super) async fn fill() -> Option<SemaphorePermit<'static>> {
    let (gate, room) = gate();
    gate.acquire_many(*room).await.ok()
}

#[cfg(test)]
mod tests;
