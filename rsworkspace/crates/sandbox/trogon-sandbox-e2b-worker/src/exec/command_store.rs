use async_nats::jetstream;
use async_trait::async_trait;
use trogon_sandbox_contract::{LaunchKey, LeaseError};
use trogon_sandbox_protocol::FailedLaunchRecords;

use super::command_custody_error::CommandCustodyError;
use super::command_owner::CommandOwner;
use super::command_phase::CommandPhase;
use super::command_record::CommandRecord;
use super::exec_error::ExecError;
use super::failure::custody_unavailable;
use super::stored_command::StoredCommand;

/// Durable, compare-and-swap custody of keyed command launches.
#[async_trait]
pub(super) trait CommandStore: Send + Sync {
    fn is_configured(&self) -> bool;

    fn configure(&self, context: jetstream::Context) -> Result<(), ExecError>;

    async fn load(
        &self,
        owner: &CommandOwner,
        launch_key: &LaunchKey,
    ) -> Result<Option<StoredCommand>, CommandCustodyError>;

    /// `None` when the key already exists.
    async fn create(&self, record: CommandRecord) -> Result<Option<StoredCommand>, CommandCustodyError>;

    /// `None` when another writer replaced the record first.
    async fn replace(
        &self,
        expected: &StoredCommand,
        next: CommandRecord,
    ) -> Result<Option<StoredCommand>, CommandCustodyError>;
}

#[async_trait]
impl FailedLaunchRecords for dyn CommandStore + '_ {
    type Stored = StoredCommand;

    fn is_canceled(stored: &StoredCommand) -> bool {
        stored.record.phase == CommandPhase::Canceled
    }

    async fn end(&self, stored: &StoredCommand) -> Result<bool, LeaseError> {
        let mut ended = stored.record.clone();
        ended.execution = None;
        ended.phase = if ended.cancel_requested {
            CommandPhase::Canceled
        } else {
            CommandPhase::Failed
        };
        Ok(self.replace(stored, ended).await?.is_some())
    }

    async fn reload(&self, stored: &StoredCommand) -> Result<StoredCommand, LeaseError> {
        self.load(&stored.record.owner, &stored.record.launch_key)
            .await?
            .ok_or_else(custody_unavailable)
    }
}
