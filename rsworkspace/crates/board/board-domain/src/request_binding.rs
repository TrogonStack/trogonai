//! Idempotent request binding aggregate: one event stream per board, owner and idempotency key.
//!
//! The first request to bind a key fixes the thread and reply it lands on. The stream's expected
//! version serializes racing requests, so every retry of a key resolves to the same destination.
use std::convert::Infallible;
use trogon_decider::{Decider, Decision, Evolve, StateSnapshot, WritePrecondition};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};
use trogonai_proto::board::requests::{RequestEventCase, RequestStateSnapshotPayloadError, state_v1, v1};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RequestBindingError {
    /// The key is already bound. Callers resolve the request against the existing binding.
    #[error("request key is already bound")]
    AlreadyBound,
    #[error("invalid {0}")]
    Invalid(&'static str),
}

/// The destination a keyed request lands on, and the fingerprint retries must match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestBinding {
    pub thread: String,
    pub reply: Option<String>,
    pub fingerprint: [u8; 32],
}

/// Current binding rebuilt from one request key's event stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestBindingState {
    binding: Option<RequestBinding>,
}

impl RequestBindingState {
    pub fn binding(&self) -> Option<&RequestBinding> {
        self.binding.as_ref()
    }
}

impl Evolve<v1::RequestEvent> for RequestBindingState {
    type Error = RequestBindingError;

    fn evolve(mut self, event: &v1::RequestEvent) -> Result<Self, Self::Error> {
        match event
            .event
            .as_ref()
            .ok_or(RequestBindingError::Invalid("request event"))?
        {
            RequestEventCase::Bound(bound) => {
                if self.binding.is_some() {
                    return Err(RequestBindingError::AlreadyBound);
                }
                self.binding = Some(binding_from_proto(bound)?);
            }
        }
        Ok(self)
    }
}

/// Binds the request key to `binding`. `imported` marks a binding copied from a legacy record.
#[derive(Clone, Debug)]
pub struct BindRequest {
    pub key: String,
    pub binding: RequestBinding,
    pub imported: bool,
}

impl Decider for BindRequest {
    type StreamId = str;
    type State = RequestBindingState;
    type Event = v1::RequestEvent;
    type DecideError = RequestBindingError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.key
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.binding.is_some() {
            return Err(RequestBindingError::AlreadyBound);
        }
        let mut bound = binding_to_proto(&command.binding);
        bound.imported = command.imported;
        Ok(Decision::event(v1::RequestEvent {
            event: Some(RequestEventCase::Bound(Box::new(bound))),
        }))
    }
}

fn binding_to_proto(binding: &RequestBinding) -> v1::RequestBound {
    v1::RequestBound {
        thread: binding.thread.clone(),
        reply: binding.reply.clone(),
        fingerprint: binding.fingerprint.to_vec(),
        imported: false,
    }
}

fn binding_from_proto(bound: &v1::RequestBound) -> Result<RequestBinding, RequestBindingError> {
    Ok(RequestBinding {
        thread: bound.thread.clone(),
        reply: bound.reply.clone(),
        fingerprint: bound
            .fingerprint
            .as_slice()
            .try_into()
            .map_err(|_| RequestBindingError::Invalid("request fingerprint"))?,
    })
}

impl StateSnapshot for RequestBindingState {
    type Payload = Self;
}

impl AsRef<Self> for RequestBindingState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for RequestBindingState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        <state_v1::RequestStateSnapshot as SnapshotType>::snapshot_type()
    }
}

impl SnapshotPayloadEncode for RequestBindingState {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        <state_v1::RequestStateSnapshot as SnapshotPayloadEncode>::encode(&state_v1::RequestStateSnapshot {
            binding: self.binding.as_ref().map(binding_to_proto).into(),
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RequestSnapshotDecodeError {
    #[error(transparent)]
    Protobuf(#[from] RequestStateSnapshotPayloadError),
    #[error(transparent)]
    Binding(#[from] RequestBindingError),
}

impl SnapshotPayloadDecode for RequestBindingState {
    type Error = RequestSnapshotDecodeError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        let snapshot = <state_v1::RequestStateSnapshot as SnapshotPayloadDecode>::decode(payload)?;
        Ok(Self {
            binding: snapshot.binding.as_option().map(binding_from_proto).transpose()?,
        })
    }
}

#[cfg(test)]
mod tests;
