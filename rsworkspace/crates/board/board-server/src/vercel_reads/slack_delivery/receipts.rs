use board_runtime::connector_delivery::{
    ConnectorCopyInput, ConnectorFilesInput, ConnectorReceiptInput, ConnectorSyncCause, ConnectorTargetKind,
};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};

use super::{INVALID_RECEIPT, ReadError, valid_ref};

#[derive(Serialize)]
pub(super) struct AttachedResponse {
    pub ok: bool,
    pub attached: bool,
}

#[derive(Deserialize)]
pub(super) struct Receipt {
    message: String,
    target: String,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Thread {
        #[serde(rename = "targetKind", deserialize_with = "target_kind")]
        target_kind: ConnectorTargetKind,
        #[serde(deserialize_with = "sync_cause")]
        cause: ConnectorSyncCause,
    },
    Message {
        external: External,
        #[serde(default, deserialize_with = "sent_files")]
        files: SentFiles,
    },
    Files {
        files: NullableFiles,
    },
    Failed {
        error: String,
    },
}

fn target_kind<'de, D: Deserializer<'de>>(deserializer: D) -> Result<ConnectorTargetKind, D::Error> {
    match String::deserialize(deserializer)?.as_str() {
        "channel" => Ok(ConnectorTargetKind::Channel),
        "thread" => Ok(ConnectorTargetKind::Thread),
        _ => Err(D::Error::custom("invalid connector target kind")),
    }
}

fn sync_cause<'de, D: Deserializer<'de>>(deserializer: D) -> Result<ConnectorSyncCause, D::Error> {
    match String::deserialize(deserializer)?.as_str() {
        "config" => Ok(ConnectorSyncCause::Config),
        "request" => Ok(ConnectorSyncCause::Request),
        _ => Err(D::Error::custom("invalid connector sync cause")),
    }
}

#[derive(Deserialize)]
pub(super) struct External {
    pub thread: String,
    pub message: String,
}

#[derive(Default)]
enum SentFiles {
    #[default]
    Unspecified,
    Provided(NullableFiles),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NullableFiles {
    Sent(Vec<String>),
    Refused(()),
}

fn sent_files<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<SentFiles, D::Error> {
    NullableFiles::deserialize(deserializer).map(SentFiles::Provided)
}

impl NullableFiles {
    fn into_input(self) -> Result<ConnectorFilesInput, ReadError> {
        match self {
            Self::Refused(()) => Ok(ConnectorFilesInput::Refused),
            Self::Sent(ids) if ids.len() <= 10 && ids.iter().all(|id| valid_external(id)) => {
                Ok(ConnectorFilesInput::Sent(ids))
            }
            Self::Sent(_) => Err(INVALID_RECEIPT),
        }
    }
}

fn valid_external(value: &str) -> bool {
    !value.is_empty() && value.encode_utf16().count() <= 300 && !value.contains('\0')
}

impl Receipt {
    pub(super) fn legacy_message(&self) -> Option<(&str, &str, &External)> {
        match &self.action {
            Action::Message {
                external,
                files: SentFiles::Unspecified,
            } => Some((&self.message, self.target.as_str(), external)),
            _ => None,
        }
    }
}

impl TryFrom<Receipt> for ConnectorReceiptInput {
    type Error = ReadError;
    fn try_from(receipt: Receipt) -> Result<Self, Self::Error> {
        let Receipt {
            message,
            target,
            action,
        } = receipt;
        if !valid_ref(&message) {
            return Err(INVALID_RECEIPT);
        }
        Ok(match action {
            Action::Thread { target_kind, cause } => Self::Thread {
                message,
                target,
                target_kind,
                cause,
            },
            Action::Message { external, files } => {
                if !valid_external(&external.message) {
                    return Err(INVALID_RECEIPT);
                }
                Self::Message {
                    message,
                    target,
                    external: ConnectorCopyInput {
                        thread: external.thread,
                        message: external.message,
                    },
                    files: match files {
                        SentFiles::Unspecified => ConnectorFilesInput::Unspecified,
                        SentFiles::Provided(files) => files.into_input()?,
                    },
                }
            }
            Action::Files { files } => Self::Files {
                message,
                target,
                files: files.into_input()?,
            },
            Action::Failed { error } => {
                if !(1..=500).contains(&error.encode_utf16().count()) || error.contains('\0') {
                    return Err(INVALID_RECEIPT);
                }
                Self::Failed { message, target, error }
            }
        })
    }
}
