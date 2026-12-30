//! Reading the four streams and running one command against them.

use std::error::Error;
use std::fmt::Display;

use trogon_agent_vault_domain::attempt::AttemptState;
use trogon_agent_vault_domain::domain::{AttemptId, GrantId, ItemId, VaultId};
use trogon_agent_vault_domain::grant::GrantState;
use trogon_agent_vault_domain::item::ItemState;
use trogon_agent_vault_domain::vault::VaultState;
use trogon_decider::{Decider, EvolveError, Terminal};
use trogon_decider_runtime::EventIdentity;
use trogon_decider_runtime::{
    AppendFailure, CommandAuthorizer, CommandExecution, CommandId, CommandPrincipal, EventDecode, EventDecodeOutcome,
    EventEncode, EventType, Evolve, ExecutionResult, ReadFrom, ReadStreamRequest, StreamAppend, StreamRead,
};

use crate::constants::CONFLICT_RETRIES;
use crate::error::{Refusal, ServiceError, map_command_error};

/// An event store that serves all four Agent Vault streams.
pub trait VaultStore:
    StreamRead<VaultId>
    + StreamAppend<VaultId>
    + StreamRead<ItemId>
    + StreamAppend<ItemId>
    + StreamRead<GrantId>
    + StreamAppend<GrantId>
    + StreamRead<AttemptId>
    + StreamAppend<AttemptId>
    + Send
    + Sync
    + 'static
{
}

impl<T> VaultStore for T where
    T: StreamRead<VaultId>
        + StreamAppend<VaultId>
        + StreamRead<ItemId>
        + StreamAppend<ItemId>
        + StreamRead<GrantId>
        + StreamAppend<GrantId>
        + StreamRead<AttemptId>
        + StreamAppend<AttemptId>
        + Send
        + Sync
        + 'static
{
}

/// A stream's replayed state.
pub(crate) trait Replayable {
    type Id: Sync;
    type Event: EventDecode;
    type State: Default + Evolve<Self::Event>;
}

pub(crate) struct Vault;
pub(crate) struct Item;
pub(crate) struct Grant;
pub(crate) struct Attempt;

impl Replayable for Vault {
    type Id = VaultId;
    type Event = trogonai_proto::agent_vault::v1alpha1::AgentVaultEvent;
    type State = VaultState;
}

impl Replayable for Item {
    type Id = ItemId;
    type Event = trogonai_proto::agent_vault::v1alpha1::VaultItemEvent;
    type State = ItemState;
}

impl Replayable for Grant {
    type Id = GrantId;
    type Event = trogonai_proto::agent_vault::v1alpha1::VaultUseGrantEvent;
    type State = GrantState;
}

impl Replayable for Attempt {
    type Id = AttemptId;
    type Event = trogonai_proto::agent_vault::v1alpha1::VaultUseAttemptEvent;
    type State = AttemptState;
}

/// Replays a stream from its beginning. A stream with no events is the
/// default state, which every `exists`-style accessor reads as absent.
pub(crate) async fn replay<K, S>(store: &S, id: &K::Id) -> Result<K::State, ServiceError>
where
    K: Replayable,
    S: StreamRead<K::Id>,
    <K::Event as EventDecode>::Error: Error + Send + Sync + 'static,
    <K::State as Evolve<K::Event>>::Error: Display,
{
    let response = store
        .read_stream(ReadStreamRequest {
            stream_id: id,
            from: ReadFrom::Beginning,
        })
        .await
        .map_err(|error| ServiceError::Storage(error.to_string()))?;
    let mut state = K::State::default();
    for stored in &response.events {
        match stored
            .decode::<K::Event>()
            .map_err(|error| ServiceError::Internal(error.to_string()))?
        {
            EventDecodeOutcome::Decoded(event) => {
                state = state
                    .evolve(&event)
                    .map_err(|error| ServiceError::Internal(error.to_string()))?;
            }
            EventDecodeOutcome::Skipped => {}
        }
    }
    Ok(state)
}

/// Runs one command with a principal and the Agent Vault authorizer.
///
/// Commands that declare `StreamUnchanged` retry on a lost append race, so a
/// concurrent add or close re-decides against what the winner wrote.
pub(crate) async fn run<S, C>(
    store: &S,
    command: &C,
    principal: &CommandPrincipal,
    command_id: Option<CommandId>,
) -> Result<ExecutionResult<C::State, C::Event>, ServiceError>
where
    C: Decider + Sync + crate::authorization::VaultCommand,
    C::State: Send,
    <C::State as Terminal>::Outcome: Into<ServiceError>,
    C::DecideError: Refusal,
    C::Event: Clone + EventType + EventIdentity + EventEncode + EventDecode,
    C::StreamId: Display + Sync,
    S: StreamRead<C::StreamId> + StreamAppend<C::StreamId>,
    crate::authorization::VaultAuthorizer: CommandAuthorizer<C>,
    EvolveError<C>: Display,
    <C::Event as EventType>::Error: Error + Send + Sync + 'static,
    <C::Event as EventEncode>::Error: Error + Send + Sync + 'static,
    <C::Event as EventDecode>::Error: Error + Send + Sync + 'static,
{
    let outcome = CommandExecution::new(store, command)
        .with_principal(principal.clone())
        .with_authorizer(crate::authorization::VaultAuthorizer)
        .with_command_id(command_id)
        .with_conflict_retry(CONFLICT_RETRIES)
        .execute()
        .await;
    outcome.map_err(|error| {
        map_command_error(error, |append| {
            <S as StreamAppend<C::StreamId>>::classify_append_failure(store, append) == AppendFailure::WriteConflict
        })
    })
}
