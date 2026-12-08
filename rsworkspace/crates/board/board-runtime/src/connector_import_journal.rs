use anyhow::{Context, Result, ensure};
use board_domain::{
    board::ChannelPath,
    thread::{ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState},
};
use trogon_decider::{EventEncode, EventType, Events, Evolve};
use trogon_decider_nats::StreamSubjectResolver;
use trogon_decider_runtime::{ExecutionResult, StreamPosition};

use crate::{
    Family, Store,
    access::{AccessError, Caller},
    batch::SubjectEvent,
    connector_admission::ConnectorIntake,
};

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
        for _ in 0..16 {
            let head = self.stream().get_info().await?.state.last_sequence;
            let adapter = self.aggregate(board, Family::Thread)?;
            let physical = adapter
                .0
                .subject_resolver()
                .resolve_subject_state(self.stream(), &command.thread_id)
                .await?;
            ensure!(
                expected.is_none() || physical.current_position == expected,
                ThreadError::ReplyConflict
            );
            let state = Box::pin(self.thread_state(board, &command.thread_id)).await?;
            let (channel, metadata, message) = match &command.action {
                ThreadAction::ImportConnectorRoot { channel, metadata, .. } => {
                    (channel.as_str(), metadata, command.thread_id.as_str())
                }
                ThreadAction::ImportConnectorReply { metadata, id, .. } => (
                    state.channel.as_deref().context(ThreadError::NoThread)?,
                    metadata,
                    id.as_str(),
                ),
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
            let events = state.decide(command)?;
            if matches!(command.action, ThreadAction::ImportConnectorReply { .. }) {
                let index = Box::pin(crate::lookup::Lookups::open(self)).await?;
                let homes = index.message_homes(board).await?;
                ensure!(
                    Box::pin(index.posted_message(board, &homes, message)).await?.is_none(),
                    ThreadError::MessageExists
                );
            }
            Box::pin(self.validate_connector_locations(board, caller, &key, &events)).await?;
            let mut batch = Vec::new();
            let mut evolved = state;
            for event in &events {
                evolved = evolved.evolve(event)?;
                batch.push(SubjectEvent::encoded(event.event_type()?, event.encode()?));
            }
            self.authorize_connector(board, caller, &channel, key.as_str()).await?;
            if let Some(intake) = intake {
                self.verify_connector_intake_command(board, caller, intake, command)
                    .await?;
            }
            if self
                .append_subject_batch_at(head, physical.subject.as_str(), &command.actor, &batch)
                .await?
            {
                return Ok(ExecutionResult {
                    state: evolved,
                    stream_position: StreamPosition::try_new(
                        head.checked_add(batch.len().try_into()?)
                            .context("connector import sequence overflow")?,
                    )?,
                    events: Events::from_vec(events).context("connector import has no event")?,
                });
            }
        }
        Err(ThreadError::RevisionConflict.into())
    }
}
