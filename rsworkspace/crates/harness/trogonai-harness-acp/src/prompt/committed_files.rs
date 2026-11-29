//! Where a committed file change is shown, over ACP.

use async_trait::async_trait;
use trogonai_harness_agent::runtime_deps::CommittedFilePublisher;
use trogonai_harness_agent::tool_contracts::{SecondaryPublicationReport, SecondarySinkOutcome};
use trogonai_harness_tooling::mutation_apply::CommittedFileHandoff;

/// The publisher an ACP turn runs with: the client draws its own changes.
#[derive(Debug, Clone, Copy, Default)]
pub struct ChangesTheClientDraws;

#[async_trait(?Send)]
impl CommittedFilePublisher for ChangesTheClientDraws {
    async fn publish(&self, _handoff: &CommittedFileHandoff) -> SecondaryPublicationReport {
        SecondaryPublicationReport {
            diff: SecondarySinkOutcome::Skipped,
            tracker: SecondarySinkOutcome::Skipped,
        }
    }
}

#[cfg(test)]
mod tests;
