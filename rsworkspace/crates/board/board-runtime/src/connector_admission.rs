use anyhow::{Result, ensure};
use board_domain::{
    board::{ChannelPath, ConnectorKey, ExternalChannel, Principal},
    thread::{ThreadEvent, ThreadState},
};
use trogon_decider_nats::StreamSubjectResolver;

use crate::{Family, Store, access::{AccessError, Caller, SlackRootImport, WriteReceipt}};

pub struct ConnectorAdmission {
    channel: ChannelPath,
}

impl ConnectorAdmission {
    pub fn channel(&self) -> &ChannelPath {
        &self.channel
    }
}

impl Store {
    pub async fn import_admitted_slack_root(
        &self,
        _board: &str,
        _caller: &Caller,
        _admission: &ConnectorAdmission,
        _request: SlackRootImport<'_>,
    ) -> Result<WriteReceipt> {
        Err(AccessError::Denied.into())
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
        ensure!(caller.profile.is_none() && caller.access.delegated_cap.is_none(), AccessError::Denied);
        let connector_key = ConnectorKey::try_from(key.to_owned())?;
        let source = ExternalChannel::new(&connector_key, external_channel.to_owned())?;
        ensure!(
            external_thread.strip_prefix(source.as_str()).is_some_and(|suffix| suffix.starts_with(':') && suffix.len() > 1),
            AccessError::Denied
        );
        let thread = crate::slack_import::root_id(caller, external_thread)?;
        let aggregate = self.aggregate(board, Family::Thread)?;
        let physical = aggregate.0.subject_resolver().resolve_subject_state(&self.stream, &thread).await?;
        if physical.current_position.is_none() {
            ensure!(!self.has_issue_reservation(board, &thread).await?, AccessError::Denied);
            let state = self.board_state(board).await?;
            let channel = state.connector_source_channel(workload, key, external_channel)
                .filter(|channel| caller.can_sync(&state, channel, key))
                .ok_or(AccessError::Denied)?
                .clone();
            return Ok(ConnectorAdmission { channel });
        }
        let state = self.state::<ThreadState, ThreadEvent>(board, Family::Thread, &thread).await?;
        let root = state.root().filter(|root| !root.is_deleted()).ok_or(AccessError::Denied)?;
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
        Ok(ConnectorAdmission { channel })
    }
}
