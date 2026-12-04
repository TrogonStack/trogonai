//! Whether what a background command filed beside a session is still readable.

use async_trait::async_trait;
use trogonai_harness_session::child_store::{ManagedChildKind, SessionChildCapability};

/// Whether the background record and log branches of one session are readable.
#[async_trait(?Send)]
pub trait ManagedRecordCheck {
    /// Returns false when either branch cannot be iterated safely.
    async fn inspect_background_branches(&self, capability: &mut SessionChildCapability) -> bool;
}

/// The production check for legacy background records an older runtime may still hold.
#[derive(Debug, Clone, Copy, Default)]
pub struct BackgroundManagedRecordCheck;

#[async_trait(?Send)]
impl ManagedRecordCheck for BackgroundManagedRecordCheck {
    async fn inspect_background_branches(&self, capability: &mut SessionChildCapability) -> bool {
        inspect_background_managed_children(capability).await
    }
}

/// Walks the two background branches a session may still carry from an older trogonai.
pub async fn inspect_background_managed_children(capability: &mut SessionChildCapability) -> bool {
    for kind in [ManagedChildKind::BackgroundRecords, ManagedChildKind::BackgroundLogs] {
        if capability.iterate(kind).await.is_err() {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests;
