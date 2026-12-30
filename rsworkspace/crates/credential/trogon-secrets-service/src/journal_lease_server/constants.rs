use std::time::Duration;

use trogon_key_custody::journal_generation::JournalStore;

pub(super) const CALL_LIMIT: Duration = Duration::from_secs(5);

/// Exact queue group for one boot-pinned journal store. Primary completions and
/// sender recoveries never share a queue.
pub(super) const fn queue(store: JournalStore) -> &'static str {
    match store {
        JournalStore::PrimaryCompletions => "journal-primary-completion-leases",
        JournalStore::SenderRecoveries => "journal-sender-recovery-leases",
    }
}
