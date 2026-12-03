use anyhow::{Result, ensure};
use board_domain::{
    board::{ChannelPath, ConnectorKey, ExternalChannel, Principal},
    thread::{ConnectorOrigin, ThreadAction, ThreadCommand, ThreadEvent, ThreadState},
};
use trogon_decider_nats::StreamSubjectResolver;

use crate::{
    Family, ResolveError, Store,
    access::{AccessError, Caller, SlackRootImport, WriteReceipt},
    connector_change::ConnectorChangeInput,
    connector_import::ConnectorPostInput,
    pull_watchers::{InboxEvent, InboxLease, PullWatcherError},
};

fn admission_error(error: anyhow::Error) -> anyhow::Error {
    if error.chain().any(|cause| {
        matches!(cause.downcast_ref::<ResolveError>(), Some(ResolveError::Displaced))
            || matches!(
                cause.downcast_ref::<crate::aggregate::ReadError>(),
                Some(crate::aggregate::ReadError::Resolve(ResolveError::Displaced))
            )
    }) {
        AccessError::Denied.into()
    } else {
        error
    }
}

pub struct ConnectorAdmission {
    board: String,
    owner: Principal,
    key: ConnectorKey,
    source: ExternalChannel,
    external_thread: String,
    channel: ChannelPath,
}

impl ConnectorAdmission {
    pub fn channel(&self) -> &ChannelPath {
        &self.channel
    }
}

pub struct ConnectorIntake {
    admission: ConnectorAdmission,
    event: InboxEvent,
    lease: String,
}

impl ConnectorIntake {
    pub fn channel(&self) -> &ChannelPath {
        self.admission.channel()
    }
    pub fn event(&self) -> &InboxEvent {
        &self.event
    }
}

impl Store {
    pub(crate) async fn refresh_connector_intake(
        &self,
        board: &str,
        caller: &Caller,
        intake: &ConnectorIntake,
    ) -> Result<()> {
        ensure!(
            intake.admission.board == board && intake.admission.owner == caller.access.principal,
            AccessError::Denied
        );
        self.authorize_connector_owner(board, caller, intake.admission.key.as_str())
            .await?;
        let event = self
            .pull_watchers()
            .await?
            .verify_inbox_lease(
                board,
                &caller.access.principal,
                intake.admission.key.as_str(),
                InboxLease {
                    id: &intake.event.id,
                    lease: &intake.lease,
                },
                crate::clock::clock_ms()?,
            )
            .await
            .map_err(intake_error)?;
        ensure!(
            serde_json::to_value(&event)? == serde_json::to_value(&intake.event)?,
            AccessError::Denied
        );
        let current = self
            .admit_connector_source(board, caller, &event.key, &event.channel, &event.thread)
            .await?;
        ensure!(current.channel == intake.admission.channel, AccessError::Denied);
        Ok(())
    }

    pub(crate) async fn verify_connector_intake_command(
        &self,
        board: &str,
        caller: &Caller,
        intake: &ConnectorIntake,
        command: &ThreadCommand,
    ) -> Result<()> {
        self.refresh_connector_intake(board, caller, intake).await?;
        let namespace = format!("{}+{}:", caller.actor(), intake.admission.key.as_str());
        ensure!(
            command.actor_is_workload
                && command
                    .actor
                    .strip_prefix(&namespace)
                    .is_some_and(|actor| !actor.is_empty()),
            AccessError::Denied
        );
        let (channel, metadata) = match &command.action {
            ThreadAction::ImportConnectorRoot { channel, metadata, .. } => (channel.clone(), Some(metadata)),
            ThreadAction::ImportConnectorReply { metadata, .. } => {
                let state = self.read_thread(board, caller, &command.thread_id).await?;
                (state.channel.ok_or(AccessError::Denied)?, Some(metadata))
            }
            ThreadAction::ImportConnectorChange { channel, from, .. } => {
                ensure!(
                    from.as_ref().is_none_or(|key| key == &intake.admission.key),
                    AccessError::Denied
                );
                let state = self.read_thread(board, caller, &command.thread_id).await?;
                ensure!(state.channel.as_deref() == Some(channel.as_str()), AccessError::Denied);
                (channel.as_str().to_owned(), None)
            }
            _ => return Err(AccessError::Denied.into()),
        };
        ensure!(channel == intake.admission.channel.as_str(), AccessError::Denied);
        if let Some(metadata) = metadata {
            ensure!(
                metadata.key == intake.admission.key
                    && metadata.from.as_ref().is_none_or(|key| key == &intake.admission.key),
                AccessError::Denied
            );
            verify_intake_origin(intake, metadata.origin.as_ref())?;
        }
        Ok(())
    }

    pub async fn admit_connector_intake(
        &self,
        board: &str,
        caller: &Caller,
        key: &str,
        proof: InboxLease<'_>,
    ) -> Result<ConnectorIntake> {
        self.authorize_connector_owner(board, caller, key).await?;
        let event = self
            .pull_watchers()
            .await?
            .verify_inbox_lease(
                board,
                &caller.access.principal,
                key,
                InboxLease {
                    id: proof.id,
                    lease: proof.lease,
                },
                crate::clock::clock_ms()?,
            )
            .await
            .map_err(intake_error)?;
        let admission = self
            .admit_connector_source(board, caller, key, &event.channel, &event.thread)
            .await?;
        Ok(ConnectorIntake {
            admission,
            event,
            lease: proof.lease.to_owned(),
        })
    }

    pub async fn import_admitted_connector_root(
        &self,
        board: &str,
        caller: &Caller,
        intake: &ConnectorIntake,
        request: ConnectorPostInput<'_>,
    ) -> Result<WriteReceipt> {
        self.refresh_connector_intake(board, caller, intake).await?;
        ensure!(
            request.key == intake.admission.key.as_str() && request.channel == intake.channel(),
            AccessError::Denied
        );
        verify_intake_origin(intake, request.origin.as_ref())?;
        Box::pin(self.post_connector(board, caller, None, request, Some(intake))).await
    }

    pub async fn import_admitted_connector_reply(
        &self,
        board: &str,
        caller: &Caller,
        intake: &ConnectorIntake,
        thread: &str,
        request: ConnectorPostInput<'_>,
    ) -> Result<WriteReceipt> {
        self.refresh_connector_intake(board, caller, intake).await?;
        ensure!(
            request.key == intake.admission.key.as_str() && request.channel == intake.channel(),
            AccessError::Denied
        );
        verify_intake_origin(intake, request.origin.as_ref())?;
        Box::pin(self.post_connector(board, caller, Some(thread), request, Some(intake))).await
    }

    pub async fn change_admitted_connector_message(
        &self,
        board: &str,
        caller: &Caller,
        intake: &ConnectorIntake,
        request: ConnectorChangeInput<'_>,
    ) -> Result<Option<String>> {
        self.refresh_connector_intake(board, caller, intake).await?;
        ensure!(request.key == intake.admission.key.as_str(), AccessError::Denied);
        match &request.target {
            crate::connector_change::ConnectorTargetInput::Origin { thread, .. }
            | crate::connector_change::ConnectorTargetInput::RootOrigin(thread) => {
                ensure!(intake_thread(intake, thread), AccessError::Denied);
            }
            crate::connector_change::ConnectorTargetInput::Message(_) => {}
        }
        Box::pin(self.change_connector_message_scoped(board, caller, request, Some(intake))).await
    }

    pub async fn import_admitted_slack_root(
        &self,
        board: &str,
        caller: &Caller,
        admission: &ConnectorAdmission,
        request: SlackRootImport<'_>,
    ) -> Result<WriteReceipt> {
        ensure!(
            admission.board == board
                && admission.owner == caller.access.principal
                && admission.key.as_str() == request.key
                && admission.external_thread == request.external_thread
                && admission.channel == *request.channel
                && request.origin.as_ref().is_some_and(|origin| {
                    origin.channel == admission.source.as_str() && origin.thread == admission.external_thread
                }),
            AccessError::Denied
        );
        let current = self
            .admit_connector_source(
                board,
                caller,
                request.key,
                admission.source.as_str(),
                request.external_thread,
            )
            .await?;
        ensure!(current.channel == admission.channel, AccessError::Denied);
        self.import_slack_root(board, caller, request).await
    }

    pub async fn admit_connector_source(
        &self,
        board: &str,
        caller: &Caller,
        key: &str,
        external_channel: &str,
        external_thread: &str,
    ) -> Result<ConnectorAdmission> {
        let Principal::Workload(workload) = &caller.access.principal else {
            return Err(AccessError::Denied.into());
        };
        ensure!(
            caller.profile.is_none() && caller.access.delegated_cap.is_none(),
            AccessError::Denied
        );
        let connector_key = ConnectorKey::try_from(key.to_owned())?;
        let source = ExternalChannel::new(&connector_key, external_channel.to_owned())?;
        ExternalChannel::new(&connector_key, external_thread.to_owned())?;
        let claimed = self
            .connector_claimed_thread(board, caller, key, external_thread)
            .await?;
        let thread = match &claimed {
            Some(thread) => thread.clone(),
            None => crate::slack_import::root_id(caller, external_thread)?,
        };
        let aggregate = self.aggregate(board, Family::Thread)?;
        let physical = aggregate
            .0
            .subject_resolver()
            .resolve_subject_state(&self.stream, &thread)
            .await
            .map_err(|error| admission_error(error.into()))?;
        let admission = |channel| ConnectorAdmission {
            board: board.into(),
            owner: caller.access.principal.clone(),
            key: connector_key.clone(),
            source: source.clone(),
            external_thread: external_thread.into(),
            channel,
        };
        if physical.current_position.is_none() {
            ensure!(claimed.is_none(), AccessError::Denied);
            ensure!(!self.has_issue_reservation(board, &thread).await?, AccessError::Denied);
            let state = self.board_state(board).await?;
            let channel = state
                .connector_source_channel(workload, key, external_channel)
                .filter(|channel| caller.can_sync(&state, channel, key))
                .ok_or(AccessError::Denied)?
                .clone();
            return Ok(admission(channel));
        }
        let state = self
            .state::<ThreadState, ThreadEvent>(board, Family::Thread, &thread)
            .await
            .map_err(admission_error)?;
        let root = state
            .root()
            .filter(|root| !root.is_deleted())
            .ok_or(AccessError::Denied)?;
        let channel: ChannelPath = state.channel.as_deref().ok_or(AccessError::Denied)?.parse()?;
        let own_import = caller.authored_message(&root.author)
            && root.sync_import.as_ref().is_some_and(|metadata| {
                metadata.key.as_str() == key
                    && metadata.origin.as_ref().is_some_and(|origin| {
                        (origin.thread() == external_thread || origin.subthread() == Some(external_thread))
                            && origin.channel().is_none_or(|channel| channel == external_channel)
                    })
            });
        let own_slack = caller.authored_message(&root.author)
            && root.slack_origin.as_ref().is_some_and(|metadata| {
                metadata.key == key
                    && metadata.origin.channel == external_channel
                    && metadata.origin.thread == external_thread
            });
        if caller.authored_message(&root.author)
            && let Some(origin) = root
                .sync_import
                .as_ref()
                .filter(|metadata| metadata.key.as_str() == key)
                .and_then(|metadata| metadata.origin.as_ref())
            && (origin.thread() == external_thread || origin.subthread() == Some(external_thread))
        {
            ensure!(
                origin.channel().is_none_or(|channel| channel == external_channel),
                AccessError::Denied
            );
        }
        ensure!(claimed.is_some() || own_import || own_slack, AccessError::Denied);
        ensure!(
            caller.can_sync(&self.board_state(board).await?, &channel, key),
            AccessError::Denied
        );
        Ok(admission(channel))
    }
}

fn intake_error(error: anyhow::Error) -> anyhow::Error {
    if matches!(
        error.downcast_ref::<PullWatcherError>(),
        Some(PullWatcherError::NoRegistration | PullWatcherError::NoMatch | PullWatcherError::StaleLease)
    ) {
        AccessError::Denied.into()
    } else {
        error
    }
}

fn intake_thread(intake: &ConnectorIntake, thread: &str) -> bool {
    thread == intake.event.thread
        || intake.event.event.get("subthread").and_then(serde_json::Value::as_str) == Some(thread)
}

fn verify_intake_origin(intake: &ConnectorIntake, origin: Option<&ConnectorOrigin>) -> Result<()> {
    if let Some(origin) = origin {
        ensure!(
            intake_thread(intake, origin.thread())
                && origin.channel().is_none_or(|channel| channel == intake.event.channel)
                && origin.subthread().is_none_or(|subthread| intake
                    .event
                    .event
                    .get("subthread")
                    .and_then(serde_json::Value::as_str)
                    == Some(subthread)),
            AccessError::Denied
        );
    }
    Ok(())
}
