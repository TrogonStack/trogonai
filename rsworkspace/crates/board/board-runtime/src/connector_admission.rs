use anyhow::Result;
use board_domain::board::ChannelPath;

use crate::{Store, access::{AccessError, Caller}};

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
        _board: &str,
        _caller: &Caller,
        _key: &str,
        _external_channel: &str,
        _external_thread: &str,
    ) -> Result<ConnectorAdmission> {
        Err(AccessError::Denied.into())
    }
}
