use std::convert::Infallible;
use std::error::Error;

use async_nats::jetstream::{self, kv};
use buffa::{Message as _, MessageName as _};
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_nats::{
    JetStreamStore, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};
use trogon_decider_runtime::{
    DeciderRuntime, EventData, EventDecode, EventEncode, EventIdentity, EventType, Native, ReadFrom, ReadStreamRequest,
    StreamRead,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProvisioningRef;

use crate::runtime::ResolveError;

#[derive(Debug, thiserror::Error)]
pub enum ProvisioningError {
    #[error("invalid provisioning intent")]
    InvalidIntent,
    #[error("operation ID already identifies a different provisioning intent")]
    Conflict,
    #[error("could not append the provisioning intent")]
    Append(#[source] Box<dyn Error + Send + Sync>),
    #[error("could not read the provisioning intent")]
    Read(#[source] Box<dyn Error + Send + Sync>),
    #[error("invalid provisioning event payload")]
    Decode(#[source] buffa::DecodeError),
    #[error("provisioning history does not match its operation")]
    History,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProvisioningWrite {
    Recorded,
    Existing,
}

#[derive(Clone)]
pub(crate) struct ProvisioningStore(DeciderRuntime<JetStreamStore<ProvisioningSubjects>, Native>);

impl ProvisioningStore {
    pub(crate) fn new(
        js: jetstream::Context,
        events: jetstream::stream::Stream,
        snapshots: kv::Store,
        prefix: &str,
    ) -> Result<Self, ResolveError> {
        let scope = SubjectScope::new(format!("{prefix}.provisioning").as_str())?;
        let store = JetStreamStore::builder(js, events, snapshots).with_subject_resolver(ProvisioningSubjects(scope));
        Ok(Self(DeciderRuntime::new(store, Native)))
    }

    pub(crate) async fn save(&self, intent: ProvisioningRef) -> Result<ProvisioningWrite, ProvisioningError> {
        let command = RecordProvisioning::try_from(intent)?;
        match self.0.execute(&command).await {
            Ok(_) => Ok(ProvisioningWrite::Recorded),
            Err(error) => match self.load(command.stream_id()).await? {
                Some(recorded) if recorded == command.0 => Ok(ProvisioningWrite::Existing),
                Some(_) => Err(ProvisioningError::Conflict),
                None => Err(ProvisioningError::Append(Box::new(error))),
            },
        }
    }

    pub(crate) async fn load(&self, operation_id: &str) -> Result<Option<ProvisioningRef>, ProvisioningError> {
        let response = self
            .0
            .store()
            .read_stream(ReadStreamRequest {
                stream_id: operation_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| ProvisioningError::Read(Box::new(error)))?;
        let [record] = response.events.as_slice() else {
            return if response.events.is_empty() && response.current_position.is_none() {
                Ok(None)
            } else {
                Err(ProvisioningError::History)
            };
        };
        let Some(event) = record
            .decode::<ProvisioningRecorded>()
            .map_err(ProvisioningError::Decode)?
        else {
            return Err(ProvisioningError::History);
        };
        if event.0.operation_id.value != operation_id {
            return Err(ProvisioningError::History);
        }
        Ok(ProvisioningState::default().evolve(&event)?.0)
    }
}

#[derive(Clone)]
struct ProvisioningSubjects(SubjectScope);

impl StreamSubjectResolver<str> for ProvisioningSubjects {
    type Error = ResolveError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.0)
    }

    async fn resolve_subject_state(
        &self,
        events: &jetstream::stream::Stream,
        operation_id: &str,
    ) -> Result<SubjectState, ResolveError> {
        if operation_id.is_empty() {
            return Err(ResolveError::InvalidStreamId(
                "missing provisioning operation ID".to_owned(),
            ));
        }
        let subject = StreamSubject::new(format!("{}{}.intent", self.0.as_prefix(), hex::encode(operation_id)))?;
        let current_position = subject_current_position(events, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[derive(Default)]
struct ProvisioningState(Option<ProvisioningRef>);

#[derive(Clone, Debug)]
struct ProvisioningRecorded(ProvisioningRef);

impl EventIdentity for ProvisioningRecorded {}

impl EventType for ProvisioningRecorded {
    type Error = Infallible;

    fn event_type(&self) -> Result<&'static str, Infallible> {
        Ok(ProvisioningRef::FULL_NAME)
    }
}

impl EventEncode for ProvisioningRecorded {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Infallible> {
        Ok(self.0.encode_to_vec())
    }
}

impl EventDecode for ProvisioningRecorded {
    type Error = buffa::DecodeError;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, buffa::DecodeError> {
        if event.event_type != ProvisioningRef::FULL_NAME {
            return Ok(None);
        }
        Ok(Some(Self(ProvisioningRef::decode_from_slice(event.payload)?)))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProvisioningIntentTerminalReason {
    Recorded,
}

impl Terminal for ProvisioningState {
    type Reason = ProvisioningIntentTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        state.0.as_ref().map(|_| ProvisioningIntentTerminalReason::Recorded)
    }
}

impl Evolve<ProvisioningRecorded> for ProvisioningState {
    type Error = ProvisioningError;

    fn evolve(self, event: &ProvisioningRecorded) -> Result<Self, ProvisioningError> {
        if self.0.is_some() {
            return Err(ProvisioningError::History);
        }
        require_intent(&event.0)?;
        Ok(Self(Some(event.0.clone())))
    }
}

struct RecordProvisioning(ProvisioningRef);

impl TryFrom<ProvisioningRef> for RecordProvisioning {
    type Error = ProvisioningError;

    fn try_from(intent: ProvisioningRef) -> Result<Self, Self::Error> {
        require_intent(&intent)?;
        Ok(Self(intent))
    }
}

impl Decider for RecordProvisioning {
    type StreamId = str;
    type State = ProvisioningState;
    type Event = ProvisioningRecorded;
    type DecideError = ProvisioningError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &str {
        self.0.operation_id.value.as_str()
    }

    fn decide(_state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, ProvisioningError> {
        Ok(Decision::event(ProvisioningRecorded(command.0.clone())))
    }
}

fn require_intent(intent: &ProvisioningRef) -> Result<(), ProvisioningError> {
    let connection = intent.connection.as_option().ok_or(ProvisioningError::InvalidIntent)?;
    if intent.operation_id.value.is_empty()
        || connection.connection_id.value.is_empty()
        || connection.resource_parent.project_id.value.is_empty()
        || connection.connector_release_ref.release_id.value.is_empty()
        || connection
            .connector_release_ref
            .resource_parent
            .connector_id
            .value
            .is_empty()
        || connection.configuration_digest.algorithm != "sha256"
        || connection.configuration_digest.value.len() != 32
        || intent.authorization_generation == 0
        || intent.owner.owner.is_none()
    {
        return Err(ProvisioningError::InvalidIntent);
    }
    Ok(())
}
