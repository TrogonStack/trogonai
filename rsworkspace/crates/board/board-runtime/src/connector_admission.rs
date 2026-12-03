use anyhow::{Result, ensure};
use board_domain::{
    board::{ChannelPath, ConnectorKey, ExternalChannel},
    thread::{ThreadEvent, ThreadState},
};

use crate::{Family, Store, access::{AccessError, Caller}};

pub struct ConnectorAdmission {
    channel: ChannelPath,
}

impl ConnectorAdmission {
    pub fn channel(&self) -> &ChannelPath {
        &self.channel
    }
}

impl Store {
    pub async fn admit_connector_source(
        &self,
        board: &str,
        caller: &Caller,
        key: &str,
        external_channel: &str,
        external_thread: &str,
    ) -> Result<ConnectorAdmission> {
        let connector_key = ConnectorKey::try_from(key.to_owned())?;
        let source = ExternalChannel::new(&connector_key, external_channel.to_owned())?;
        ensure!(
            external_thread.strip_prefix(source.as_str()).is_some_and(|suffix| suffix.starts_with(':') && suffix.len() > 1),
            AccessError::Denied
        );
        let thread = crate::slack_import::root_id(caller, external_thread)?;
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
