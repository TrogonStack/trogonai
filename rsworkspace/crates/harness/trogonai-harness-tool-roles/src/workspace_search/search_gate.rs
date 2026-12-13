//! How many host searches may walk the workspace at once.
//!
//! A search walk opens directories and files as it goes, so searches running
//! side by side share the process's descriptor ceiling. A grep asked for
//! context also keeps each matching file open until it has read the context
//! around its matches, so it can hold one descriptor per matching file. Out of
//! descriptors, a walk skips what it cannot open and reports the result as
//! possibly incomplete (#2561). So the gate counts each search by the
//! descriptors it may hold and admits as many as the soft limit has room for:
//! plain walks side by side, a grep that keeps its files open alone when the
//! limit is low.

use std::sync::OnceLock;

use tokio::sync::{Semaphore, SemaphorePermit};
use trogonai_harness_host::{FileDescriptorBudget, FileDescriptorLimit, FileDescriptorLimitError};
use trogonai_harness_host_native::NativeFileDescriptorLimit;
use trogonai_harness_workspace::COLLECTION_CAP;

/// Descriptors left for everything else the process holds: sockets, pipes,
/// the journal, a store's open files.
const DESCRIPTORS_KEPT_FREE: u64 = 64;

/// Descriptors a walk that keeps no file open is counted as holding. Measured
/// over a real repository, one grep peaked at 12 descriptors in the process
/// and eight side by side at 37, so a soft limit of 256 still admits a full
/// read group of eight.
const DESCRIPTORS_PER_WALK: u32 = 16;

/// Descriptors a grep that keeps its matched files open is counted as
/// holding: its walk plus one per kept match's file, and it keeps at most
/// [`COLLECTION_CAP`] matches (#2561).
const DESCRIPTORS_PER_KEEPING_GREP: u32 = DESCRIPTORS_PER_WALK + COLLECTION_CAP as u32;

/// The most descriptors the gate hands out however high the ceiling: enough
/// for the largest read group a tool may declare, 64 walks.
const MOST_DESCRIPTORS: u64 = 64 * DESCRIPTORS_PER_KEEPING_GREP as u64;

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
    static GATE: OnceLock<(Semaphore, u32)> = OnceLock::new();
    let (gate, room) = GATE.get_or_init(|| {
        let room = descriptors_for_searches(NativeFileDescriptorLimit::new().budget());
        (Semaphore::new(room as usize), room)
    });
    gate.acquire_many(search_cost(*room, keeps_matched_files)).await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many searches of one kind run at once under a soft limit of `soft`.
    fn at_once(soft: u64, keeps_matched_files: bool) -> u32 {
        let room = descriptors_for_searches(Ok(FileDescriptorBudget::new(soft, u64::MAX)));
        room / search_cost(room, keeps_matched_files)
    }

    #[test]
    fn a_low_descriptor_limit_still_admits_a_full_read_group_of_walks() {
        assert_eq!(at_once(256, false), 12);
    }

    #[test]
    fn a_grep_that_keeps_its_files_open_runs_alone_under_a_low_limit() {
        assert_eq!(at_once(256, true), 1);
        assert_eq!(at_once(1024, true), 1);
        assert_eq!(at_once(0, true), 1);
        assert_eq!(at_once(0, false), 1);
    }

    #[test]
    fn a_high_or_unknown_limit_admits_the_largest_read_group() {
        assert_eq!(at_once(1_048_576, true), 64);
        assert_eq!(
            at_once(u64::MAX, false),
            64 * DESCRIPTORS_PER_KEEPING_GREP / DESCRIPTORS_PER_WALK
        );
        let room = descriptors_for_searches(Err(FileDescriptorLimitError::Unsupported));
        assert_eq!(room / search_cost(room, true), 64);
    }
}
