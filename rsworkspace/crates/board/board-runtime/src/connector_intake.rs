use anyhow::{Result, ensure};
use board_domain::{
    board::{ChannelPath, ConnectorKey, ExternalChannel, Principal},
    thread::{ConnectorOrigin, ThreadAction, ThreadCommand, ThreadEvent, ThreadState},
};
use trogon_decider_nats::StreamSubjectResolver;

use crate::{
    Family, ResolveError, Store,
    caller::{AccessError, Caller},
    pull_watchers::{InboxEvent, InboxLease, PullWatcherError},
};

fn admission_error(error: anyhow::Error) -> anyhow::Error {
    if error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ResolveError>(),
            Some(ResolveError::Displaced | ResolveError::Deleted)
        ) || matches!(
            cause.downcast_ref::<crate::aggregate::ReadError>(),
            Some(crate::aggregate::ReadError::Resolve(
                ResolveError::Displaced | ResolveError::Deleted
            ))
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
    pub(crate) fn board(&self) -> &str {
        &self.board
    }
    pub(crate) fn owner(&self) -> &Principal {
        &self.owner
    }
    pub(crate) fn key(&self) -> &ConnectorKey {
        &self.key
    }
    pub(crate) fn source(&self) -> &ExternalChannel {
        &self.source
    }
    pub(crate) fn external_thread(&self) -> &str {
        &self.external_thread
    }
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
    pub(crate) fn key(&self) -> &ConnectorKey {
        &self.admission.key
    }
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
                (
                    state.channel.as_deref().ok_or(AccessError::Denied)?.to_owned(),
                    Some(metadata),
                )
            }
            ThreadAction::ImportConnectorChange { channel, from, .. } => {
                ensure!(
                    from.as_ref()
                        .is_none_or(|key| key.value == intake.admission.key.as_str()),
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
                metadata
                    .key
                    .as_option()
                    .is_some_and(|key| key.value == intake.admission.key.as_str())
                    && metadata
                        .from
                        .as_option()
                        .is_none_or(|key| key.value == intake.admission.key.as_str()),
                AccessError::Denied
            );
            verify_intake_origin(intake, metadata.origin.as_option())?;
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
            && root.sync_import.as_option().is_some_and(|metadata| {
                metadata.key.as_option().is_some_and(|stored| stored.value == key)
                    && metadata.origin.as_option().is_some_and(|origin| {
                        (origin.thread() == external_thread || origin.subthread() == Some(external_thread))
                            && origin.channel().is_none_or(|channel| channel == external_channel)
                    })
            });
        let own_slack = caller.authored_message(&root.author)
            && root.slack_origin.as_option().is_some_and(|metadata| {
                metadata.key == key
                    && metadata.origin.channel == external_channel
                    && metadata.origin.thread == external_thread
            });
        if caller.authored_message(&root.author)
            && let Some(origin) = root
                .sync_import
                .as_option()
                .filter(|metadata| metadata.key.as_option().is_some_and(|stored| stored.value == key))
                .and_then(|metadata| metadata.origin.as_option())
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

pub(crate) fn intake_thread(intake: &ConnectorIntake, thread: &str) -> bool {
    thread == intake.event.thread
        || intake.event.event.get("subthread").and_then(serde_json::Value::as_str) == Some(thread)
}

pub(crate) fn verify_intake_origin(intake: &ConnectorIntake, origin: Option<&ConnectorOrigin>) -> Result<()> {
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
