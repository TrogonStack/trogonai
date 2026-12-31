//! Direct attachment upload aggregate: one event stream per board and attachment id.
//!
//! A ticket admits bytes until it expires; the expiry is checked when a payload is admitted, not
//! when it is selected. The first payload to land is selected, and finishing publishes that
//! payload as the attachment. The stream's expected version serializes racing
//! payloads, so exactly one is ever selected.
use std::convert::Infallible;
use trogon_decider::{Active, Decider, Decision, Evolve, StateSnapshot, Terminal, WritePrecondition};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};
use trogonai_board_threads_proto::uploads::{UploadEventCase, UploadStateSnapshotPayloadError, state_v1, v1};

use crate::{
    board::Principal,
    principal_proto::{principal_from_proto, principal_to_proto},
    thread::Attachment,
};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UploadError {
    #[error("upload not found")]
    Missing,
    #[error("upload already started")]
    AlreadyStarted,
    #[error("the upload already has bytes")]
    AlreadyUploaded,
    #[error("no bytes have been uploaded yet")]
    NotUploaded,
    #[error("the upload already finished")]
    AlreadyFinished,
    #[error("the upload selected another object")]
    OtherObject,
    #[error("invalid {0}")]
    Invalid(&'static str),
}

/// What a direct upload admits: the attachment it describes, who may upload, the digest of the
/// upload capability, and when the capability lapses in Unix seconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadTicket {
    pub attachment: Attachment,
    pub uploader: Principal,
    pub proof: [u8; 32],
    pub expires_at: u64,
}

/// The object published by the finished attachment upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentUploadOutcome {
    pub object_key: String,
}

/// Where a started upload stands. Each stage carries the selected object once there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadStage {
    Pending,
    Uploaded(String),
    Finished(AttachmentUploadOutcome),
}

impl UploadStage {
    pub fn object_key(&self) -> Option<&str> {
        match self {
            Self::Pending => None,
            Self::Uploaded(key) => Some(key),
            Self::Finished(outcome) => Some(&outcome.object_key),
        }
    }
}

/// Current upload rebuilt from one upload's event stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UploadState {
    upload: Option<(UploadTicket, UploadStage)>,
}

impl UploadState {
    pub fn ticket(&self) -> Option<&UploadTicket> {
        self.upload.as_ref().map(|(ticket, _)| ticket)
    }

    pub fn stage(&self) -> Option<&UploadStage> {
        self.upload.as_ref().map(|(_, stage)| stage)
    }
}

impl Evolve<v1::UploadEvent> for UploadState {
    type Error = UploadError;

    fn evolve(mut self, event: &v1::UploadEvent) -> Result<Self, Self::Error> {
        match event.event.as_ref().ok_or(UploadError::Invalid("upload event"))? {
            UploadEventCase::Started(started) => {
                if self.upload.is_some() {
                    return Err(UploadError::AlreadyStarted);
                }
                self.upload = Some((ticket_from_proto(started)?, UploadStage::Pending));
            }
            UploadEventCase::Selected(selected) => match &mut self.upload {
                Some((_, stage @ UploadStage::Pending)) => *stage = UploadStage::Uploaded(selected.object_key.clone()),
                Some(_) => return Err(UploadError::AlreadyUploaded),
                None => return Err(UploadError::Missing),
            },
            UploadEventCase::Finished(finished) => match &mut self.upload {
                Some((_, stage @ UploadStage::Uploaded(_))) if stage.object_key() == Some(&finished.object_key) => {
                    *stage = UploadStage::Finished(AttachmentUploadOutcome {
                        object_key: finished.object_key.clone(),
                    });
                }
                Some(_) => return Err(UploadError::Invalid("upload finish")),
                None => return Err(UploadError::Missing),
            },
        }
        Ok(self)
    }
}

impl Terminal for UploadState {
    type Outcome = AttachmentUploadOutcome;

    fn terminal_outcome(&self) -> Option<&Self::Outcome> {
        match self.stage()? {
            UploadStage::Finished(outcome) => Some(outcome),
            UploadStage::Pending | UploadStage::Uploaded(_) => None,
        }
    }
}

/// One change to a direct upload.
#[derive(Clone, Debug)]
pub enum UploadAction {
    /// Issues a fresh ticket.
    Start(UploadTicket),
    /// Selects the object a payload landed in while the ticket is pending. The payload was
    /// admitted before the ticket expired, so selection does not check the expiry again.
    Select { object_key: String },
    /// Publishes the selected object.
    Finish { object_key: String },
}

#[derive(Clone, Debug)]
pub struct UploadCommand {
    pub key: String,
    pub action: UploadAction,
}

impl Decider for UploadCommand {
    type StreamId = str;
    type State = UploadState;
    type Event = v1::UploadEvent;
    type DecideError = UploadError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.key
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        match &command.action {
            UploadAction::Start(ticket) => {
                if state.upload.is_some() {
                    return Err(UploadError::AlreadyStarted);
                }
                Ok(Decision::event(started(ticket)))
            }
            UploadAction::Select { object_key } => {
                let (_, stage) = state.upload.as_ref().ok_or(UploadError::Missing)?;
                if *stage != UploadStage::Pending {
                    return Err(UploadError::AlreadyUploaded);
                }
                Ok(Decision::event(selected(object_key)))
            }
            UploadAction::Finish { object_key } => {
                let stage = state.stage().ok_or(UploadError::Missing)?;
                let selected = stage.object_key().ok_or(UploadError::NotUploaded)?;
                if selected != object_key {
                    return Err(UploadError::OtherObject);
                }
                Ok(Decision::event(finished(object_key)))
            }
        }
    }
}

fn started(ticket: &UploadTicket) -> v1::UploadEvent {
    v1::UploadEvent {
        event: Some(UploadEventCase::Started(Box::new(ticket_to_proto(ticket)))),
    }
}

fn selected(object_key: &str) -> v1::UploadEvent {
    v1::UploadEvent {
        event: Some(UploadEventCase::Selected(Box::new(v1::PayloadSelected {
            object_key: object_key.to_owned(),
        }))),
    }
}

fn finished(object_key: &str) -> v1::UploadEvent {
    v1::UploadEvent {
        event: Some(UploadEventCase::Finished(Box::new(v1::UploadFinished {
            object_key: object_key.to_owned(),
        }))),
    }
}

fn ticket_to_proto(ticket: &UploadTicket) -> v1::UploadStarted {
    v1::UploadStarted {
        attachment: ticket.attachment.clone().into(),
        uploader: principal_to_proto(&ticket.uploader).into(),
        proof: ticket.proof.to_vec(),
        expires_at: ticket.expires_at,
    }
}

fn ticket_from_proto(started: &v1::UploadStarted) -> Result<UploadTicket, UploadError> {
    let uploader = started
        .uploader
        .as_option()
        .and_then(principal_from_proto)
        .ok_or(UploadError::Invalid("upload uploader"))?;
    let mut attachment = started
        .attachment
        .as_option()
        .cloned()
        .ok_or(UploadError::Invalid("upload attachment"))?;
    if !attachment.uploader.is_set() {
        attachment.uploader = principal_to_proto(&uploader).into();
    }
    Ok(UploadTicket {
        attachment,
        uploader,
        proof: started
            .proof
            .as_slice()
            .try_into()
            .map_err(|_| UploadError::Invalid("upload proof"))?,
        expires_at: started.expires_at,
    })
}

impl StateSnapshot for UploadState {
    type Payload = Self;
}

impl AsRef<Self> for UploadState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for UploadState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        <state_v1::UploadStateSnapshot as SnapshotType>::snapshot_type()
    }
}

impl SnapshotPayloadEncode for UploadState {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        let snapshot = match &self.upload {
            None => state_v1::UploadStateSnapshot::default(),
            Some((ticket, stage)) => state_v1::UploadStateSnapshot {
                ticket: ticket_to_proto(ticket).into(),
                object_key: stage.object_key().map(str::to_owned),
                finished: matches!(stage, UploadStage::Finished(_)),
            },
        };
        <state_v1::UploadStateSnapshot as SnapshotPayloadEncode>::encode(&snapshot)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UploadSnapshotDecodeError {
    #[error(transparent)]
    Protobuf(#[from] UploadStateSnapshotPayloadError),
    #[error(transparent)]
    Upload(#[from] UploadError),
}

impl SnapshotPayloadDecode for UploadState {
    type Error = UploadSnapshotDecodeError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        let snapshot = <state_v1::UploadStateSnapshot as SnapshotPayloadDecode>::decode(payload)?;
        let Some(started) = snapshot.ticket.as_option() else {
            return Ok(Self::default());
        };
        let stage = match (snapshot.object_key, snapshot.finished) {
            (None, false) => UploadStage::Pending,
            (Some(key), false) => UploadStage::Uploaded(key),
            (Some(object_key), true) => UploadStage::Finished(AttachmentUploadOutcome { object_key }),
            (None, true) => return Err(UploadError::Invalid("upload snapshot").into()),
        };
        Ok(Self {
            upload: Some((ticket_from_proto(started)?, stage)),
        })
    }
}

#[cfg(test)]
mod tests;
