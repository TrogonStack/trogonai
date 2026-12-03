use std::collections::BTreeMap;

use anyhow::Result;
use board_domain::{
    board::ChannelPath,
    thread::{ActorProfile, ConnectorOrigin, Content, Labels},
};

use crate::{
    Store,
    access::{Caller, WriteReceipt},
};

pub struct ConnectorPostInput<'a> {
    pub channel: &'a ChannelPath,
    pub key: &'a str,
    pub from: Option<&'a str>,
    pub id: Option<&'a str>,
    pub author: &'a str,
    pub display: ActorProfile,
    pub content: Content,
    pub labels: Labels,
    pub no_sync: bool,
    pub origin: Option<ConnectorOrigin>,
    pub mentioned: BTreeMap<String, ActorProfile>,
    pub attachments: Vec<String>,
    pub after: Option<&'a str>,
}

impl Store {
    pub async fn import_connector_root(
        &self,
        _board: &str,
        _caller: &Caller,
        _input: ConnectorPostInput<'_>,
    ) -> Result<WriteReceipt> {
        Err(crate::InvalidRequest("generic connector imports are unavailable").into())
    }
}
