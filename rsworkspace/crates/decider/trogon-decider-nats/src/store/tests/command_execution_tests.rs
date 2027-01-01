use std::{
    convert::Infallible,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use async_nats::jetstream::{self, kv};
use serde::{Deserialize, Serialize};
use serde_json::json;
use trogon_decider_runtime::store_contract::assert_store_contract;
use trogon_decider_runtime::{
    CommandError, Decider, DeciderRuntime, Decision, EventData, EventDecode, EventEncode, EventIdentity, EventType,
    Native, ReadFrom, ReadStreamRequest, ReplayError, ReplayLimit, ReplayLimitExceededError, StoreError, StreamRead,
    StreamWritePrecondition, WritePrecondition,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::env::{ReadEnv, SystemEnv};

use crate::{
    JetStreamStore, JetStreamStoreError, OptimisticConcurrencyConflictError, StreamStoreError, StreamSubject,
    StreamSubjectResolver, SubjectScope, SubjectState, subject_current_position,
};

mod recovery_tests;

const CREATED_EVENT_TYPE: &str = "test.command-execution.created.v1";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum CreateState {
    #[default]
    Missing,
    Created,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct CreatedEvent {
    stream_id: String,
}

impl EventIdentity for CreatedEvent {}

impl EventType for CreatedEvent {
    type Error = Infallible;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(CREATED_EVENT_TYPE)
    }
}

impl EventEncode for CreatedEvent {
    type Error = serde_json::Error;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

impl EventDecode for CreatedEvent {
    type Error = serde_json::Error;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        if event.event_type != CREATED_EVENT_TYPE {
            return Ok(None);
        }

        serde_json::from_slice(event.payload).map(Some)
    }
}

#[derive(Debug, Clone)]
struct CreateCommand {
    stream_id: String,
    observed_states: Arc<Mutex<Vec<CreateState>>>,
}

impl CreateCommand {
    fn new(stream_id: &str) -> Self {
        Self {
            stream_id: stream_id.to_string(),
            observed_states: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn observed_states(&self) -> Vec<CreateState> {
        self.observed_states.lock().expect("lock observed states").clone()
    }
}

impl Decider for CreateCommand {
    type StreamId = str;
    type State = CreateState;
    type Event = CreatedEvent;
    type DecideError = std::convert::Infallible;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(
        state: trogon_decider_runtime::Active<Self::State>,
        command: &Self,
    ) -> Result<Decision<Self>, Self::DecideError> {
        command
            .observed_states
            .lock()
            .expect("lock observed states")
            .push(*state);

        Ok(Decision::event(CreatedEvent {
            stream_id: command.stream_id.clone(),
        }))
    }
}

const APPENDED_EVENT_TYPE: &str = "test.command-execution.appended.v1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct AppendedEvent {
    stream_id: String,
}

impl EventIdentity for AppendedEvent {}

impl EventType for AppendedEvent {
    type Error = Infallible;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(APPENDED_EVENT_TYPE)
    }
}

impl EventEncode for AppendedEvent {
    type Error = serde_json::Error;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

impl EventDecode for AppendedEvent {
    type Error = serde_json::Error;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        if event.event_type != APPENDED_EVENT_TYPE {
            return Ok(None);
        }

        serde_json::from_slice(event.payload).map(Some)
    }
}

/// A command that unconditionally appends one event, regardless of the
/// stream's current state. Unlike [`CreateCommand`], repeated calls against
/// the same stream never fail at the decide step, which is what lets these
/// tests drive a stream through several appends to exercise
/// [`StreamWritePrecondition::StreamExists`] and [`StreamWritePrecondition::At`].
#[derive(Debug, Clone)]
struct AppendCommand {
    stream_id: String,
}

impl AppendCommand {
    fn new(stream_id: &str) -> Self {
        Self {
            stream_id: stream_id.to_string(),
        }
    }
}

impl Decider for AppendCommand {
    type StreamId = str;
    type State = AppendState;
    type Event = AppendedEvent;
    type DecideError = Infallible;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(
        _state: trogon_decider_runtime::Active<Self::State>,
        command: &Self,
    ) -> Result<Decision<Self>, Self::DecideError> {
        Ok(Decision::event(AppendedEvent {
            stream_id: command.stream_id.clone(),
        }))
    }
}

/// [`AppendCommand`]'s sibling declaring [`WritePrecondition::StreamExists`].
///
/// The guard under test has to come from the decider now that a caller cannot supply one, so each
/// variant this file exercises needs its own declaration.
#[derive(Debug, Clone)]
struct ExistingAppendCommand {
    stream_id: String,
}

impl ExistingAppendCommand {
    fn new(stream_id: &str) -> Self {
        Self {
            stream_id: stream_id.to_string(),
        }
    }
}

impl Decider for ExistingAppendCommand {
    type StreamId = str;
    type State = AppendState;
    type Event = AppendedEvent;
    type DecideError = Infallible;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamExists;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(
        _state: trogon_decider_runtime::Active<Self::State>,
        command: &Self,
    ) -> Result<Decision<Self>, Self::DecideError> {
        Ok(Decision::event(AppendedEvent {
            stream_id: command.stream_id.clone(),
        }))
    }
}

/// [`AppendCommand`]'s sibling declaring [`WritePrecondition::Any`], used to seed a stream without
/// its own guard getting in the way of the guard the test is actually about.
#[derive(Debug, Clone)]
struct UnguardedAppendCommand {
    stream_id: String,
}

impl UnguardedAppendCommand {
    fn new(stream_id: &str) -> Self {
        Self {
            stream_id: stream_id.to_string(),
        }
    }
}

impl Decider for UnguardedAppendCommand {
    type StreamId = str;
    type State = AppendState;
    type Event = AppendedEvent;
    type DecideError = Infallible;
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            weakened_write_precondition,
            reason = "the fixture exists to prove an unguarded append reaches the store as one, which is the case it cannot make with a guard"
        )
    )]
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::Any;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(
        _state: trogon_decider_runtime::Active<Self::State>,
        command: &Self,
    ) -> Result<Decision<Self>, Self::DecideError> {
        Ok(Decision::event(AppendedEvent {
            stream_id: command.stream_id.clone(),
        }))
    }
}

#[derive(Debug, thiserror::Error)]
enum TestSubjectResolverError {
    #[error(transparent)]
    InvalidSubject(#[from] async_nats::SubjectError),
    #[error(transparent)]
    ReadPosition(#[from] StreamStoreError),
}

#[derive(Debug, Clone, Copy)]
struct TestSubjectResolver;

impl StreamSubjectResolver<str> for TestSubjectResolver {
    type Error = TestSubjectResolverError;

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let subject = StreamSubject::new(format!("decider.commands.{stream_id}"))?;
        let current_position = subject_current_position(events_stream, &subject).await?;

        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

struct Harness {
    _server: JetStreamTestServer,
    store: JetStreamStore<TestSubjectResolver>,
}

impl Harness {
    async fn start() -> Self {
        let server = JetStreamTestServer::start().await;
        let js = server.jetstream().await;
        let events_stream = js
            .create_stream(jetstream::stream::Config {
                name: "COMMAND_EXECUTION".to_string(),
                subjects: vec!["decider.commands.>".to_string()],
                allow_atomic_publish: true,
                ..Default::default()
            })
            .await
            .expect("create command events stream");
        let snapshot_bucket = js
            .create_key_value(kv::Config {
                bucket: "COMMAND_EXECUTION_SNAPSHOTS".to_string(),
                ..Default::default()
            })
            .await
            .expect("create command snapshot bucket");
        let store =
            JetStreamStore::builder(js, events_stream, snapshot_bucket).with_subject_resolver(TestSubjectResolver);

        Self { _server: server, store }
    }
}

#[tokio::test]
async fn retained_store_contract() {
    let harness = Harness::start().await;
    let race = assert_store_contract(&harness.store).await;
    if let Some(path) = SystemEnv.var_os("TROGONAI_DECIDER_STORE_TRACE") {
        let replies = if race.first_won {
            ["committed", "conflict"]
        } else {
            ["conflict", "committed"]
        };
        let observations = [
            json!({"state": {"history": &race.history[..1]}}),
            json!({"state": {"reply": replies, "history": race.history}}),
            json!({"state": {"reply": replies, "suffix": race.suffix, "readDone": true, "observed": race.history.len()}}),
        ];
        std::fs::write(PathBuf::from(path), serde_json::to_vec(&observations).unwrap()).unwrap();
    }
}

#[tokio::test]
async fn a_no_stream_command_creates_a_fresh_stream_through_command_execution() {
    let harness = Harness::start().await;
    let command = CreateCommand::new("fresh");

    let result = DeciderRuntime::new(&harness.store, Native)
        .execute(&command)
        .await
        .expect("fresh create should succeed");

    assert_eq!(result.state, CreateState::Created);
    assert_eq!(
        result.events.as_slice(),
        [CreatedEvent {
            stream_id: "fresh".into()
        }]
    );
    assert_eq!(command.observed_states(), [CreateState::Missing]);
}

#[tokio::test]
async fn a_no_stream_command_rejects_an_existing_stream_at_append_without_replay() {
    let harness = Harness::start().await;
    let first = CreateCommand::new("existing");
    let first_result = DeciderRuntime::new(&harness.store, Native)
        .execute(&first)
        .await
        .expect("first create should succeed");
    let second = CreateCommand::new("existing");

    let error = DeciderRuntime::new(&harness.store, Native)
        .execute(&second)
        .await
        .expect_err("second create should conflict");

    assert!(
        matches!(
            &error,
            CommandError::Store(StoreError::Append(JetStreamStoreError::OptimisticConcurrencyConflict(
                OptimisticConcurrencyConflictError::WithPosition {
                    stream_id,
                    expected: StreamWritePrecondition::NoStream,
                    current_position,
                }
            ))) if stream_id == "existing" && *current_position == first_result.stream_position
        ),
        "expected an append OCC conflict, got {error:?}"
    );
    assert_eq!(second.observed_states(), [CreateState::Missing]);
}

#[tokio::test]
async fn concurrent_no_stream_creates_have_one_winner_and_one_append_conflict() {
    let harness = Harness::start().await;
    let first = CreateCommand::new("concurrent");
    let second = CreateCommand::new("concurrent");

    let runtime = DeciderRuntime::new(&harness.store, Native);
    let (first_result, second_result) = tokio::join!(runtime.execute(&first), runtime.execute(&second),);

    let (success, conflict) = match (first_result, second_result) {
        (Ok(success), Err(conflict)) | (Err(conflict), Ok(success)) => (success, conflict),
        (first_result, second_result) => {
            panic!("expected one success and one conflict, got {first_result:?} and {second_result:?}")
        }
    };

    assert!(matches!(
        conflict,
        CommandError::Store(StoreError::Append(JetStreamStoreError::OptimisticConcurrencyConflict(
            OptimisticConcurrencyConflictError::WithPosition {
                stream_id,
                expected: StreamWritePrecondition::NoStream,
                ..
            } | OptimisticConcurrencyConflictError::NoPosition {
                stream_id,
                expected: StreamWritePrecondition::NoStream,
            }
        ))) if stream_id == "concurrent"
    ));
    assert_eq!(first.observed_states(), [CreateState::Missing]);
    assert_eq!(second.observed_states(), [CreateState::Missing]);

    let replay = harness
        .store
        .read_stream(ReadStreamRequest {
            stream_id: "concurrent",
            from: ReadFrom::Beginning,
        })
        .await
        .expect("read concurrent stream");

    assert_eq!(replay.current_position, Some(success.stream_position));
    assert_eq!(replay.events.len(), 1);
}

#[tokio::test]
async fn a_stream_exists_command_rejects_a_missing_stream() {
    let harness = Harness::start().await;
    let command = ExistingAppendCommand::new("stream-exists-missing");

    let error = DeciderRuntime::new(&harness.store, Native)
        .execute(&command)
        .await
        .expect_err("StreamExists should reject a stream with no prior events");

    assert!(
        matches!(
            &error,
            CommandError::Store(StoreError::Append(JetStreamStoreError::OptimisticConcurrencyConflict(
                OptimisticConcurrencyConflictError::NoPosition {
                    stream_id,
                    expected: StreamWritePrecondition::StreamExists,
                }
            ))) if stream_id == "stream-exists-missing"
        ),
        "expected a StreamExists OCC conflict, got {error:?}"
    );
}

#[tokio::test]
async fn a_stream_exists_command_accepts_an_already_created_stream() {
    let harness = Harness::start().await;
    let stream_id = "stream-exists-present";
    let first = UnguardedAppendCommand::new(stream_id);
    DeciderRuntime::new(&harness.store, Native)
        .execute(&first)
        .await
        .expect("first append should succeed");

    let second = ExistingAppendCommand::new(stream_id);
    let result = DeciderRuntime::new(&harness.store, Native)
        .execute(&second)
        .await
        .expect("StreamExists should accept a stream with a prior event");

    assert_eq!(result.state, AppendState(2));
}

#[tokio::test]
async fn an_expected_revision_matching_the_current_position_is_accepted() {
    let harness = Harness::start().await;
    let stream_id = "at-precondition-expected";
    let first = UnguardedAppendCommand::new(stream_id);
    let first_result = DeciderRuntime::new(&harness.store, Native)
        .execute(&first)
        .await
        .expect("first append should succeed");

    let second = AppendCommand::new(stream_id);
    let result = DeciderRuntime::new(&harness.store, Native)
        .execute(&second)
        .with_expected_revision(first_result.stream_position)
        .await
        .expect("an expected revision matching the current position should succeed");

    assert_eq!(result.state, AppendState(2));
}

#[tokio::test]
async fn a_stale_expected_revision_is_rejected() {
    let harness = Harness::start().await;
    let stream_id = "at-precondition-stale";
    let first = UnguardedAppendCommand::new(stream_id);
    let first_result = DeciderRuntime::new(&harness.store, Native)
        .execute(&first)
        .await
        .expect("first append should succeed");

    let second = AppendCommand::new(stream_id);
    DeciderRuntime::new(&harness.store, Native)
        .execute(&second)
        .with_expected_revision(first_result.stream_position)
        .await
        .expect("second append should succeed");

    let third = AppendCommand::new(stream_id);
    let error = DeciderRuntime::new(&harness.store, Native)
        .execute(&third)
        .with_expected_revision(first_result.stream_position)
        .await
        .expect_err("an expected revision against a stale position should conflict");

    assert!(
        matches!(
            &error,
            CommandError::Store(StoreError::Append(JetStreamStoreError::OptimisticConcurrencyConflict(
                OptimisticConcurrencyConflictError::WithPosition {
                    stream_id,
                    expected: StreamWritePrecondition::At(position),
                    ..
                }
            ))) if stream_id == "at-precondition-stale" && *position == first_result.stream_position
        ),
        "expected an At OCC conflict, got {error:?}"
    );
}

#[tokio::test]
async fn append_with_replay_limit_caps_the_replay_read_below_the_stream_length() {
    let harness = Harness::start().await;
    let stream_id = "replay-limit-bounded";

    for _ in 0..5 {
        DeciderRuntime::new(&harness.store, Native)
            .execute(&UnguardedAppendCommand::new(stream_id))
            .await
            .expect("seed append should succeed");
    }

    let limit = ReplayLimit::try_new(2).expect("non-zero replay limit");
    let command = UnguardedAppendCommand::new(stream_id);
    let error = DeciderRuntime::new(&harness.store, Native)
        .with_replay_limit(limit)
        .execute(&command)
        .await
        .expect_err("a five-event stream should exceed a replay limit of two");

    assert!(
        matches!(
            &error,
            CommandError::Replay(ReplayError::LimitExceeded(ReplayLimitExceededError {
                limit: error_limit,
                replayed_event_count: 3,
            })) if *error_limit == limit
        ),
        "expected the read to stop at limit + 1 events instead of the full five-event stream, got {error:?}"
    );
}

/// A resolver that declares one subtree and resolves into another.
///
/// The bug this stands in for is not exotic: a resolver composing a prefix it
/// took from the wrong variable, or a caller handing it an id that already
/// carries someone else's prefix. Nothing below the resolver can tell that
/// subject from a legitimate one, which is the whole reason the scope is
/// declared separately.
#[derive(Debug, Clone)]
struct EscapingSubjectResolver {
    scope: SubjectScope,
}

impl StreamSubjectResolver<str> for EscapingSubjectResolver {
    type Error = TestSubjectResolverError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let subject = StreamSubject::new(format!("decider.commands.{stream_id}"))?;
        let current_position = subject_current_position(events_stream, &subject).await?;

        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

async fn escaping_harness() -> (JetStreamTestServer, JetStreamStore<EscapingSubjectResolver>) {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events_stream = js
        .create_stream(jetstream::stream::Config {
            name: "SCOPE_ESCAPE".to_string(),
            subjects: vec!["decider.commands.>".to_string()],
            allow_atomic_publish: true,
            ..Default::default()
        })
        .await
        .expect("create command events stream");
    let snapshot_bucket = js
        .create_key_value(kv::Config {
            bucket: "SCOPE_ESCAPE_SNAPSHOTS".to_string(),
            ..Default::default()
        })
        .await
        .expect("create command snapshot bucket");
    let store =
        JetStreamStore::builder(js, events_stream, snapshot_bucket).with_subject_resolver(EscapingSubjectResolver {
            scope: SubjectScope::new("decider.other_tenant").expect("the scope is a valid prefix"),
        });

    (server, store)
}

#[tokio::test]
async fn a_resolver_that_leaves_its_declared_scope_is_refused_before_the_append() {
    let (_server, store) = escaping_harness().await;
    let command = CreateCommand::new("escapee");

    let error = DeciderRuntime::new(&store, Native)
        .execute(&command)
        .await
        .expect_err("a subject outside the declared scope must not be written");

    assert!(
        matches!(
            &error,
            CommandError::Store(StoreError::Append(JetStreamStoreError::SubjectOutsideScope { subject, scope }))
                if subject == "decider.commands.escapee" && scope == "decider.other_tenant.>"
        ),
        "expected a scope escape, got {error:?}"
    );

    // The refusal has to be worth something: the subject the resolver reached
    // for must hold nothing afterwards. A check that fires after the publish
    // would satisfy the assertion above and still have crossed the boundary.
    let residue = StreamRead::<str>::read_stream(
        &JetStreamStore::builder(
            store.as_jetstream().clone(),
            store.events_stream().clone(),
            store.snapshot_bucket().clone(),
        )
        .with_subject_resolver(TestSubjectResolver),
        ReadStreamRequest {
            stream_id: "escapee",
            from: ReadFrom::Beginning,
        },
    )
    .await
    .expect("reading through an unscoped resolver is allowed");
    assert!(
        residue.events.is_empty(),
        "the escaping append must have written nothing"
    );
}

#[tokio::test]
async fn the_read_path_refuses_an_escaping_subject_too() {
    let (_server, store) = escaping_harness().await;

    let error = StreamRead::<str>::read_stream(
        &store,
        ReadStreamRequest {
            stream_id: "escapee",
            from: ReadFrom::Beginning,
        },
    )
    .await
    .expect_err("a subject outside the declared scope must not be read");

    assert!(
        matches!(
            &error,
            JetStreamStoreError::SubjectOutsideScope { subject, scope }
                if subject == "decider.commands.escapee" && scope == "decider.other_tenant.>"
        ),
        "expected a scope escape, got {error:?}"
    );
}

#[tokio::test]
async fn a_resolver_inside_its_declared_scope_is_left_alone() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let events_stream = js
        .create_stream(jetstream::stream::Config {
            name: "SCOPE_HONORED".to_string(),
            subjects: vec!["decider.commands.>".to_string()],
            allow_atomic_publish: true,
            ..Default::default()
        })
        .await
        .expect("create command events stream");
    let snapshot_bucket = js
        .create_key_value(kv::Config {
            bucket: "SCOPE_HONORED_SNAPSHOTS".to_string(),
            ..Default::default()
        })
        .await
        .expect("create command snapshot bucket");
    let store =
        JetStreamStore::builder(js, events_stream, snapshot_bucket).with_subject_resolver(EscapingSubjectResolver {
            scope: SubjectScope::new("decider.commands").expect("the scope is a valid prefix"),
        });

    let command = CreateCommand::new("resident");
    let result = DeciderRuntime::new(&store, Native)
        .execute(&command)
        .await
        .expect("a subject inside the declared scope is written normally");

    assert_eq!(result.state, CreateState::Created);
}

impl trogon_decider_runtime::Evolve<CreatedEvent> for CreateState {
    type Error = Infallible;

    fn evolve(self, _event: &CreatedEvent) -> Result<Self, Self::Error> {
        Ok(CreateState::Created)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CreationTerminalReason {
    Created,
}

impl trogon_decider_runtime::Terminal for CreateState {
    type Reason = CreationTerminalReason;

    fn terminal_reason(state: trogon_decider_runtime::TerminalCheck<Self>) -> Option<Self::Reason> {
        matches!(state.into_state(), Self::Created).then_some(CreationTerminalReason::Created)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct AppendState(u32);

impl trogon_decider_runtime::Evolve<AppendedEvent> for AppendState {
    type Error = Infallible;

    fn evolve(self, _event: &AppendedEvent) -> Result<Self, Self::Error> {
        Ok(Self(self.0 + 1))
    }
}

impl trogon_decider_runtime::Terminal for AppendState {
    type Reason = std::convert::Infallible;

    fn terminal_reason(_: trogon_decider_runtime::TerminalCheck<Self>) -> Option<Self::Reason> {
        None
    }
}
