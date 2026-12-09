use serde::{Deserialize, Serialize};

use super::{ConnectorCopy, ConnectorFiles, ConnectorTarget, ThreadError};
use crate::principal_id::PrincipalId;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorTargetKind {
    Channel,
    Thread,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorSyncCause {
    Config,
    Request,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConnectorDeliveryAction {
    Thread {
        target_kind: ConnectorTargetKind,
        cause: ConnectorSyncCause,
    },
    Message {
        external: ConnectorCopy,
        files: ConnectorFiles,
    },
    Files {
        files: ConnectorFiles,
    },
    Failed {
        error: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "DeliveryInput", into = "DeliveryInput")]
pub struct ConnectorDelivery {
    owner: PrincipalId,
    target: ConnectorTarget,
    action: ConnectorDeliveryAction,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct DeliveryInput {
    owner: PrincipalId,
    target: ConnectorTarget,
    action: ConnectorDeliveryAction,
}

impl ConnectorDelivery {
    pub fn new(
        owner: PrincipalId,
        target: ConnectorTarget,
        action: ConnectorDeliveryAction,
    ) -> Result<Self, ThreadError> {
        DeliveryInput { owner, target, action }.try_into()
    }
    pub fn owner(&self) -> &PrincipalId {
        &self.owner
    }
    pub fn target(&self) -> &ConnectorTarget {
        &self.target
    }
    pub fn action(&self) -> &ConnectorDeliveryAction {
        &self.action
    }
    pub fn key(&self) -> &str {
        self.target.key()
    }
    pub fn kind(&self) -> &'static str {
        match self.action {
            ConnectorDeliveryAction::Thread { .. } => "thread.synced",
            ConnectorDeliveryAction::Message { .. } => "message.synced",
            ConnectorDeliveryAction::Files { .. } => "message.files_synced",
            ConnectorDeliveryAction::Failed { .. } => "message.sync_failed",
        }
    }
}

impl TryFrom<DeliveryInput> for ConnectorDelivery {
    type Error = ThreadError;
    fn try_from(input: DeliveryInput) -> Result<Self, Self::Error> {
        let invalid = match &input.action {
            ConnectorDeliveryAction::Message { external, .. } => external.thread().key() != input.target.key(),
            ConnectorDeliveryAction::Files { files } => files.is_unspecified(),
            ConnectorDeliveryAction::Failed { error } => {
                !(1..=500).contains(&error.encode_utf16().count()) || error.contains('\0')
            }
            ConnectorDeliveryAction::Thread { .. } => false,
        };
        if invalid {
            return Err(ThreadError::Invalid("connector delivery"));
        }
        Ok(Self {
            owner: input.owner,
            target: input.target,
            action: input.action,
        })
    }
}

impl From<ConnectorDelivery> for DeliveryInput {
    fn from(value: ConnectorDelivery) -> Self {
        Self {
            owner: value.owner,
            target: value.target,
            action: value.action,
        }
    }
}
