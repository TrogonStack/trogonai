use std::collections::BTreeMap;

use anyhow::Result;
use board_domain::board::ChannelPath;
use serde::{Deserialize, Serialize};

use crate::{Store, access::Caller};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorTargetKind { Channel, Thread }

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorSyncCause { Config, Request }

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectorFilesInput { Unspecified, Refused, Sent(Vec<String>) }

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectorCopyInput { pub thread: String, pub message: String }

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectorReceiptInput {
    Thread { message: String, target: String, target_kind: ConnectorTargetKind, cause: ConnectorSyncCause },
    Message { message: String, target: String, external: ConnectorCopyInput, files: ConnectorFilesInput },
    Files { message: String, target: String, files: ConnectorFilesInput },
    Failed { message: String, target: String, error: String },
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectorDeliveryError {
    #[error("external location is already synced with another native location")]
    AlreadySynced,
    #[error("message thread does not sync with this target")]
    NotTarget,
    #[error("invalid connector delivery receipt")]
    Invalid,
    #[error("connector delivery receipt conflicts with an existing receipt")]
    Conflict,
    #[error("connector delivery records are unavailable")]
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConnectorAttachmentOutcome { Attached, Existing }

#[derive(Debug)]
pub struct ConnectorReceiptOutcome { pub attached: Option<ConnectorAttachmentOutcome> }

pub struct ConnectorThreadLink {
    pub root: String,
    pub channel: ChannelPath,
    pub targets: Vec<String>,
    pub external: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ConnectorCopyRecord {
    pub thread: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Option<Vec<String>>>,
}

impl Store {
    pub(crate) async fn connector_claimed_thread(&self, _board: &str, _caller: &Caller, _key: &str, _external_thread: &str) -> Result<Option<String>> {
        Ok(None)
    }
    pub async fn connector_thread_link(&self, _board: &str, _caller: &Caller, _id: &str) -> Result<ConnectorThreadLink> {
        Err(ConnectorDeliveryError::Unavailable.into())
    }

    pub async fn connector_copies(&self, _board: &str, _caller: &Caller, _ids: &[String]) -> Result<BTreeMap<String, BTreeMap<String, ConnectorCopyRecord>>> {
        Err(ConnectorDeliveryError::Unavailable.into())
    }

    pub async fn record_connector_receipt(&self, _board: &str, _caller: &Caller, _input: ConnectorReceiptInput) -> Result<ConnectorReceiptOutcome> {
        if let ConnectorReceiptInput::Thread { target, target_kind: ConnectorTargetKind::Thread, .. } = &_input
            && let Some((key, _)) = target.split_once(':') {
            self.connector_claimed_thread(_board, _caller, key, target).await?;
        }
        Err(ConnectorDeliveryError::Unavailable.into())
    }
}
