use anyhow::{Context, Result, ensure};
use board_domain::{
    board::ChannelPath,
    thread::{ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState, ThreadWrite},
};
use trogon_decider_runtime::{CommandSuccess, StreamPosition};

use crate::{
    Store,
    access::{AccessError, Caller},
    connector_admission::ConnectorIntake,
    connector_claims::ConnectorClaims,
    connector_write::ConnectorWriteIds,
    thread_revision::is_revision_conflict,
};

struct ImportAttempt {
    ids: ConnectorWriteIds,
    claims: ConnectorClaims,
}

#[cfg(test)]
mod append_fault_test_hook;

impl Store {
    pub(crate) async fn append_connector_import(
        &self,
        board: &str,
        caller: &Caller,
        command: &ThreadCommand,
        expected: Option<StreamPosition>,
    ) -> Result<CommandSuccess<ThreadState, ThreadEvent>> {
        self.append_connector_import_with_ids(board, caller, command, expected, ConnectorWriteIds::default())
            .await
    }

    pub(crate) async fn append_connector_import_with_ids(
        &self,
        board: &str,
        caller: &Caller,
        command: &ThreadCommand,
        expected: Option<StreamPosition>,
        ids: ConnectorWriteIds,
    ) -> Result<CommandSuccess<ThreadState, ThreadEvent>> {
        Box::pin(self.append_connector_import_scoped(board, caller, command, expected, None, ids)).await
    }

    pub(crate) async fn append_connector_import_scoped(
        &self,
        board: &str,
        caller: &Caller,
        command: &ThreadCommand,
        expected: Option<StreamPosition>,
        intake: Option<&ConnectorIntake>,
        ids: ConnectorWriteIds,
    ) -> Result<CommandSuccess<ThreadState, ThreadEvent>> {
        ensure!(
            command.actor_is_workload && caller.authored_message(&command.actor),
            AccessError::Denied
        );
        let mut attempt = ImportAttempt {
            ids,
            claims: ConnectorClaims::default(),
        };
        let outcome =
            Box::pin(self.append_connector_import_attempts(board, caller, command, expected, intake, &mut attempt))
                .await;
        Box::pin(self.settle_connector_claims(board, caller, &attempt.claims, &outcome)).await;
        outcome
    }

    /// Retries the import on revision conflicts, collecting in `claims` every location and message id
    /// it claimed alone in any attempt.
    ///
    /// The message id's owner is the whole thread, not this write, so another write into the same
    /// thread can rely on it. That write shares the id before its own append, which keeps it from
    /// going back when this import is refused.
    async fn append_connector_import_attempts(
        &self,
        board: &str,
        caller: &Caller,
        command: &ThreadCommand,
        expected: Option<StreamPosition>,
        intake: Option<&ConnectorIntake>,
        attempt: &mut ImportAttempt,
    ) -> Result<CommandSuccess<ThreadState, ThreadEvent>> {
        let write = ThreadWrite::new(command, self.live_run_details)?;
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
            let events = state.decide(&write)?;
            self.authorize_connector(board, caller, &channel, key.as_str()).await?;
            if let Some(intake) = intake {
                self.verify_connector_intake_command(board, caller, intake, command)
                    .await?;
            }
            Box::pin(self.reserve_connector_locations(board, caller, &key, &events, &mut attempt.claims)).await?;
            if let ThreadAction::ImportConnectorReply { id, .. } = &command.action {
                // Another thread holding the id refuses the append, and the locations go back when
                // the import settles.
                self.reserve_connector_message_id(board, &command.thread_id, id, &mut attempt.claims)
                    .await?;
            }
            #[cfg(test)]
            if append_fault_test_hook::take(&command.thread_id) {
                anyhow::bail!("injected failure between reservation and append");
            }
            #[cfg(test)]
            crate::connector_claims::commit_pause_test_hook::wait(&command.thread_id).await;
            match Box::pin(self.commit_thread_with_ids(board, command, &seen, attempt.ids)).await {
                Err(error) if is_revision_conflict(&error) => {}
                result => return result,
            }
        }
        Err(ThreadError::RevisionConflict.into())
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
