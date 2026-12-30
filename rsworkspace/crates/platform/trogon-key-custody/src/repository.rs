//! Repository over the registration event stream.
//!
//! Registration uses the decider's `NoStream` precondition. Every later
//! command requires the caller's observed stream position, so the append is
//! guarded by `StreamWritePrecondition::At(expected_revision)` and a stale
//! writer cannot overwrite a concurrent lifecycle change.

use std::convert::Infallible;

use crate::commands::{KeyCustodyDecideError, RegisterKeyBackendCommand};
use crate::event_codec::KeyBackendEvent;
use crate::projection::{AuthoritativeRegistration, AuthoritativeRegistrationReader, KeyCustodyProjection};
use crate::state::{EvolveError, KeyCustodyState};
use trogon_decider::{Decider, EventPayloadError, Events, Evolve};
use trogon_decider_runtime::{
    CommandError, CommandExecution, CommandId, ExecutionResult, ReadFrom, ReadStreamRequest, StreamAppend,
    StreamPosition, StreamRead,
};

/// Command execution error for the registration stream.
pub type CustodyCommandError<ReadError, AppendError> = CommandError<
    KeyCustodyDecideError,
    EvolveError,
    Infallible,
    ReadError,
    AppendError,
    EventPayloadError<buffa::DecodeError>,
    EventPayloadError<buffa::DecodeError>,
    EventPayloadError<buffa::DecodeError>,
    crate::KeyBackendOutcome,
>;

/// Successful command execution result.
pub type CustodyExecution = ExecutionResult<KeyCustodyState, KeyBackendEvent>;

#[derive(Clone, Debug)]
pub struct KeyCustodyRepository<S> {
    store: S,
}

/// Reads authoritative state by replaying the registration stream.
#[derive(Clone, Debug)]
pub struct RepositoryRegistrationReader<S> {
    repository: KeyCustodyRepository<S>,
}

impl<S> RepositoryRegistrationReader<S> {
    pub fn new(repository: KeyCustodyRepository<S>) -> Self {
        Self { repository }
    }
}

impl<S> AuthoritativeRegistrationReader for RepositoryRegistrationReader<S>
where
    S: StreamRead<str> + Clone + Send + Sync + 'static,
{
    type Error = LoadError<<S as StreamRead<str>>::Error>;

    async fn registration(&self, key_backend_id: &str) -> Result<Option<AuthoritativeRegistration>, Self::Error> {
        let loaded = self.repository.load(key_backend_id).await?;
        Ok(AuthoritativeRegistration::from_state(&loaded.state))
    }
}

impl<S> KeyCustodyRepository<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &S {
        &self.store
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoadedRegistration {
    pub state: KeyCustodyState,
    pub position: Option<StreamPosition>,
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError<ReadError: std::error::Error + 'static> {
    #[error("registration stream read failed: {0}")]
    Read(#[source] ReadError),
    #[error("registration event decode failed: {0}")]
    Decode(#[from] EventPayloadError<buffa::DecodeError>),
    #[error("registration event replay failed: {0}")]
    Evolve(#[from] EvolveError),
}

#[derive(Debug, thiserror::Error)]
pub enum RepositoryError<ReadError, AppendError, ProjectionError>
where
    ReadError: std::error::Error + 'static,
    AppendError: std::error::Error + 'static,
    ProjectionError: std::error::Error + 'static,
{
    #[error("command failed: {0}")]
    Command(#[source] CustodyCommandError<ReadError, AppendError>),
    #[error("projection failed: {0}")]
    Projection(#[source] ProjectionError),
}

impl<S> KeyCustodyRepository<S>
where
    S: StreamRead<str>,
{
    /// Replays the registration stream from the beginning.
    pub async fn load(
        &self,
        key_backend_id: &str,
    ) -> Result<LoadedRegistration, LoadError<<S as StreamRead<str>>::Error>> {
        let response = self
            .store
            .read_stream(ReadStreamRequest {
                stream_id: key_backend_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(LoadError::Read)?;
        let mut state = KeyCustodyState::default();
        for stored in &response.events {
            if let Some(event) = stored.decode::<KeyBackendEvent>()?.into_decoded() {
                state = state.evolve(&event)?;
            }
        }
        Ok(LoadedRegistration {
            state,
            position: response.current_position,
        })
    }
}

impl<S> KeyCustodyRepository<S>
where
    S: StreamRead<str> + StreamAppend<str>,
{
    /// Creates a registration stream. Retries use the same command id at the
    /// dispatch layer; this method never supplies an expected revision.
    pub async fn register(
        &self,
        command: &RegisterKeyBackendCommand,
    ) -> Result<CustodyExecution, CustodyCommandError<<S as StreamRead<str>>::Error, <S as StreamAppend<str>>::Error>>
    {
        self.register_with_command_id(command, None).await
    }

    /// Creates a registration stream with a stable command id so an
    /// at-least-once retry derives the same event ids.
    pub async fn register_with_command_id(
        &self,
        command: &RegisterKeyBackendCommand,
        command_id: impl Into<Option<CommandId>>,
    ) -> Result<CustodyExecution, CustodyCommandError<<S as StreamRead<str>>::Error, <S as StreamAppend<str>>::Error>>
    {
        CommandExecution::new(&self.store, command)
            .with_command_id(command_id)
            .execute()
            .await
    }

    /// Executes a non-creation command against the caller's observed revision.
    pub async fn execute<C>(
        &self,
        command: &C,
        expected_revision: StreamPosition,
    ) -> Result<CustodyExecution, CustodyCommandError<<S as StreamRead<str>>::Error, <S as StreamAppend<str>>::Error>>
    where
        C: Decider<
                StreamId = str,
                State = KeyCustodyState,
                Event = KeyBackendEvent,
                DecideError = KeyCustodyDecideError,
            > + Sync,
    {
        self.execute_with_command_id(command, expected_revision, None).await
    }

    /// Executes a non-creation command with a stable command id for
    /// at-least-once retries.
    pub async fn execute_with_command_id<C>(
        &self,
        command: &C,
        expected_revision: StreamPosition,
        command_id: impl Into<Option<CommandId>>,
    ) -> Result<CustodyExecution, CustodyCommandError<<S as StreamRead<str>>::Error, <S as StreamAppend<str>>::Error>>
    where
        C: Decider<
                StreamId = str,
                State = KeyCustodyState,
                Event = KeyBackendEvent,
                DecideError = KeyCustodyDecideError,
            > + Sync,
    {
        CommandExecution::new(&self.store, command)
            .with_expected_revision(expected_revision)
            .with_command_id(command_id)
            .execute()
            .await
    }
}

/// Applies a committed event batch to a projection. A projection failure does
/// not roll back the stream; callers can rebuild the projection by replaying
/// the registration stream.
pub async fn apply_events<P: KeyCustodyProjection>(
    projection: &P,
    events: &Events<KeyBackendEvent>,
) -> Result<(), P::Error> {
    for event in events.iter() {
        projection.apply(event).await?;
    }
    Ok(())
}
