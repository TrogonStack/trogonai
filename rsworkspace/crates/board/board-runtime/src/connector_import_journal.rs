use anyhow::{Context, Result, ensure};
use board_domain::{
    board::ChannelPath,
    thread::{ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState},
};
use trogon_decider_runtime::{ExecutionResult, StreamPosition};

use crate::{
    Store,
    access::{AccessError, Caller},
    connector_admission::ConnectorIntake,
    connector_claims::refused_before_write,
    thread_revision::is_revision_conflict,
};

#[cfg(test)]
mod append_fault_test_hook;

impl Store {
    pub(crate) async fn append_connector_import(
        &self,
        board: &str,
        caller: &Caller,
        command: &ThreadCommand,
        expected: Option<StreamPosition>,
    ) -> Result<ExecutionResult<ThreadState, ThreadEvent>> {
        Box::pin(self.append_connector_import_scoped(board, caller, command, expected, None)).await
    }

    pub(crate) async fn append_connector_import_scoped(
        &self,
        board: &str,
        caller: &Caller,
        command: &ThreadCommand,
        expected: Option<StreamPosition>,
        intake: Option<&ConnectorIntake>,
    ) -> Result<ExecutionResult<ThreadState, ThreadEvent>> {
        ensure!(
            command.actor_is_workload && caller.authored_message(&command.actor),
            AccessError::Denied
        );
        for _ in 0..crate::constants::THREAD_WRITE_ATTEMPTS {
            let seen = self.observe_thread(board, &command.thread_id).await?;
            ensure!(
                expected.is_none() || seen.position == expected,
                ThreadError::ReplyConflict
            );
            let state = &seen.state;
            let (channel, metadata) = match &command.action {
                ThreadAction::ImportConnectorRoot { channel, metadata, .. } => (channel.as_str(), metadata),
                ThreadAction::ImportConnectorReply { metadata, .. } => {
                    (state.channel.as_deref().context(ThreadError::NoThread)?, metadata)
                }
                _ => return Err(AccessError::Denied.into()),
            };
            let channel: ChannelPath = channel.parse()?;
            let metadata_key = metadata
                .key
                .as_option()
                .context(ThreadError::Invalid("connector key"))?;
            if let Some(origin) = metadata.origin.as_option() {
                let stored_key = board_domain::board::ConnectorKey::try_from(metadata_key.value.clone())?;
                crate::connector_import::validate_origin_for_import(
                    origin,
                    &stored_key,
                    metadata.from.as_option().map(|key| key.value.as_str()),
                )?;
            }
            let key = self
                .authorize_connector(board, caller, &channel, metadata_key.value.as_str())
                .await?;
            // The Thread stream is the authority for a duplicate message id: the decider rejects an
            // id its own history already holds, and the append below is pinned to this revision.
            let events = state.decide(command)?;
            self.authorize_connector(board, caller, &channel, key.as_str()).await?;
            if let Some(intake) = intake {
                self.verify_connector_intake_command(board, caller, intake, command)
                    .await?;
            }
            let acquired = Box::pin(self.reserve_connector_locations(board, caller, &key, &events)).await?;
            if let ThreadAction::ImportConnectorReply { id, .. } = &command.action
                && let Err(error) = self
                    .reserve_message_id(board, &command.thread_id, id, Some(command.fingerprint()?))
                    .await
            {
                // Another thread holds the id, so this append cannot happen: give back the locations
                // it would have claimed.
                if refused_before_write(&error) {
                    self.release_acquired(board, &acquired).await;
                }
                return Err(error);
            }
            #[cfg(test)]
            if append_fault_test_hook::take(&command.thread_id) {
                anyhow::bail!("injected failure between reservation and append");
            }
            match Box::pin(self.commit_thread(board, command, &seen)).await {
                Err(error) if is_revision_conflict(&error) => {}
                result => return result,
            }
        }
        Err(ThreadError::RevisionConflict.into())
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
