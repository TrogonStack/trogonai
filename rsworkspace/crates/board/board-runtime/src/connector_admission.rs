use anyhow::{Result, ensure};
use board_domain::{
    board::{ChannelPath, ConnectorKey, ExternalChannel, Principal},
    thread::{ThreadEvent, ThreadState},
};
use trogon_decider_nats::StreamSubjectResolver;

use crate::{
    Family, ResolveError, Store,
    access::{AccessError, Caller, SlackRootImport, WriteReceipt},
    connector_change::ConnectorChangeInput,
    connector_import::ConnectorPostInput,
    pull_watchers::{InboxEvent, InboxLease},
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
    pub(crate) async fn verify_connector_intake_command(
        &self,
        _board: &str,
        _caller: &Caller,
        _intake: &ConnectorIntake,
        _command: &board_domain::thread::ThreadCommand,
    ) -> Result<()> {
        Err(crate::InvalidRequest("generic inbox source admission is unavailable").into())
    }

    pub async fn admit_connector_intake(
        &self,
        _board: &str,
        _caller: &Caller,
        _key: &str,
        _proof: InboxLease<'_>,
    ) -> Result<ConnectorIntake> {
        Err(crate::InvalidRequest("generic inbox source admission is unavailable").into())
    }

    pub async fn import_admitted_connector_root(
        &self,
        _board: &str,
        _caller: &Caller,
        _intake: &ConnectorIntake,
        _request: ConnectorPostInput<'_>,
    ) -> Result<WriteReceipt> {
        Err(crate::InvalidRequest("generic inbox source admission is unavailable").into())
    }

    pub async fn import_admitted_connector_reply(
        &self,
        _board: &str,
        _caller: &Caller,
        _intake: &ConnectorIntake,
        _thread: &str,
        _request: ConnectorPostInput<'_>,
    ) -> Result<WriteReceipt> {
        Err(crate::InvalidRequest("generic inbox source admission is unavailable").into())
    }

    pub async fn change_admitted_connector_message(
        &self,
        _board: &str,
        _caller: &Caller,
        _intake: &ConnectorIntake,
        _request: ConnectorChangeInput<'_>,
    ) -> Result<Option<String>> {
        Err(crate::InvalidRequest("generic inbox source admission is unavailable").into())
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
        ensure!(
            external_thread
                .strip_prefix(source.as_str())
                .is_some_and(|suffix| suffix.starts_with(':') && suffix.len() > 1),
            AccessError::Denied
        );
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
        let metadata = root.slack_origin.as_ref().ok_or(AccessError::Denied)?;
        let channel: ChannelPath = state.channel.as_deref().ok_or(AccessError::Denied)?.parse()?;
        ensure!(
            caller.authored_message(&root.author)
                && metadata.key == key
                && metadata.origin.channel == external_channel
                && metadata.origin.thread == external_thread
                && caller.can_sync(&self.board_state(board).await?, &channel, key),
            AccessError::Denied
        );
        Ok(admission(channel))
    }
}
