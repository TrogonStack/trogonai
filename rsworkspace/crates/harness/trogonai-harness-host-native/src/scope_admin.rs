//! Durable scope mutation shares the native journal's authority transaction.

use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::scope_lifecycle::{ScopeAdminError, ScopeAdminStore, ScopeChange, ScopeChangeReceipt};

#[async_trait::async_trait]
impl ScopeAdminStore for crate::durable_journal::DurableJournalStore {
    async fn change_scope(
        &self,
        journal: &JournalId,
        change: ScopeChange,
    ) -> Result<ScopeChangeReceipt, ScopeAdminError> {
        self.change_scope_policy(journal, change).await
    }
}
