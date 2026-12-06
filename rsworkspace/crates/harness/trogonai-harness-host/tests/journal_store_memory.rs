//! The in-memory store holds to the journal store contract.

#![cfg(feature = "test-support")]

use std::future::Future;

use trogonai_harness_host::journal::{JournalCursor, JournalId, JournalStore, JournalStoreError};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_host::test_support::journal_store::Fixture;

#[derive(Default)]
struct MemoryFixture(MemoryJournalStore);

impl Fixture for MemoryFixture {
    fn store(&self) -> &dyn JournalStore {
        &self.0
    }

    fn takeover(&self, id: &JournalId) -> impl Future<Output = Result<JournalCursor, JournalStoreError>> + Send {
        std::future::ready(self.0.takeover(id))
    }
}

trogonai_harness_host::journal_store_cases!(trogonai_harness_host::test_support::block_on, async {
    MemoryFixture::default()
});
