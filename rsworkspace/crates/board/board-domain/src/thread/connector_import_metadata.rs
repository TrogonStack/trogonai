use super::{ConnectorActor, ConnectorLink, ConnectorOrigin};
use crate::board::ConnectorKey;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorImportMetadata {
    pub key: ConnectorKey,
    pub from: Option<ConnectorKey>,
    pub origin: Option<ConnectorOrigin>,
    pub author: ConnectorActor,
    pub mentioned: BTreeMap<String, ConnectorActor>,
    pub links: Vec<ConnectorLink>,
}
