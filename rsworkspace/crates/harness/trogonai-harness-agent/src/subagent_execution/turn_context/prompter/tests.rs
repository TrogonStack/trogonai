use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll, Waker};

use futures_executor::block_on;
use trogonai_harness_permissions::PromptAnswer;
use trogonai_harness_permissions::{PermissionRuleSet, SessionGrants, SessionPermissions};
use trogonai_harness_session::loaded_writable::LoadedWritableSession;
use trogonai_harness_session::log::Options;
use trogonai_harness_subagent::approval_persistence::DurableRegistry;
use trogonai_harness_subagent::approval_registry::Registry;
use trogonai_harness_subagent::authority::{
    HostAuthority, HostAuthorityInput, HostResolveError, HostResolver, Resolver,
};
use trogonai_harness_subagent::configuration::Configuration;
use trogonai_harness_subagent::control_store::{Record, Store};
use trogonai_harness_subagent::lifecycle::{Mode, State};
use trogonai_harness_subagent::name::SubagentName;
use trogonai_harness_subagent::notification::{NotificationPolicy, NotificationPolicyInput};
use trogonai_harness_subagent::queue::{QueueStatus, QueuedMessage};
use trogonai_harness_subagent::work_events::{TransitionInput, append_revision};
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::{ModelId, SessionId, ToolCallId, ToolName, WorkId};

use crate::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};

use super::super::SessionWrite;
use super::super::tests::{Harness, home, opened, store_in};
use super::*;

const CHILD: &str = "child";
const PARENT: &str = "parent";
const WORK: &str = "work";

fn session_id(id: &str) -> SessionId {
    SessionId::new(id).expect("the test names a session")
}

fn operation(id: &str) -> OperationId {
    OperationId::new(id).expect("the test names an operation")
}

fn call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("the test names a call"),
        ToolName::new("read_file").expect("the test names a tool"),
        "{}".to_owned(),
    )
}

fn request() -> PermissionRequest {
    PermissionRequest::new(1, "read a file").expect("a question trogonai would ask")
}

fn grant(permission: &str, pattern: &str) -> SessionGrant {
    SessionGrant::new(permission, pattern)
}

fn route() -> PromptRoute {
    PromptRoute {
        model: ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
        authorization: Credential::new("secret").expect("a non-empty credential").into(),
        credential_source: None,
    }
}

fn permission_snapshot() -> PermissionSnapshot {
    PermissionSnapshot {
        mode: trogonai_harness_contracts::permission::PermissionMode::Auto,
    }
}

fn prompt(text: &str) -> QueuedPrompt {
    QueuedPrompt::new(text, route(), permission_snapshot())
}

/// A host that hands out the same authority to whoever asks.
struct FixedHost(HostAuthority);

impl HostResolver for FixedHost {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Ok(self.0.clone())
    }
}

fn fixed_host() -> FixedHost {
    FixedHost(HostAuthority::capture(HostAuthorityInput {
        tools: vec![ToolName::new("read_file").expect("the test names a tool")],
        integrations: Vec::new(),
        rules: PermissionRuleSet::new(Vec::new()),
        grants: SessionGrants::new(),
        permission_state: SessionPermissions::new(),
        mcp_view: None,
    }))
}

/// A record with one piece of work that arrived, started, and is running.
///
/// Built by replaying the moves rather than by writing the queue entry
/// down, for the same reason
/// [`approval_work_tests::record_with_work`](super::super::permission::approval_work_tests::record_with_work)
/// is: a record whose queue says a thing its events never say is not one
/// The runtime could have left behind, and the store refuses it. Simplified to the
/// one status these tests need rather than shared with that module, which
/// this one cannot reach (see the module doc).
fn record_with_running_work() -> Record {
    let mut record = Record {
        child_id: session_id(CHILD),
        generation: 0,
        parent_id: Some(session_id(PARENT)),
        mode: Mode::Persistent,
        configuration: Configuration {
            name: SubagentName::new(CHILD).expect("the test names a subagent"),
            model: None,
            effort: None,
            permission_mode: trogonai_harness_contracts::permission::PermissionMode::Yolo,
            notifications: NotificationPolicy::validated(NotificationPolicyInput::default())
                .expect("a notification policy"),
            access: trogonai_harness_subagent::ChildAccess::Full,
            isolation: trogonai_harness_subagent::ChildIsolation::Shared,
        },
        state: State::Queued,
        archived_from: None,
        queue: vec![QueuedMessage::new(
            operation(WORK),
            session_id(PARENT),
            "work",
            UnixMillis::new(1),
        )],
        events: Vec::new(),
        operations: Vec::new(),
        next_event_sequence: 1,
        notification_cursor: 0,
        events_evicted_through: 0,
        queue_evicted: false,
        legacy_replay_closed: false,
        model_replay_floor: 0,
        human_replay_floor: 0,
        model_epoch_high: 0,
        human_epoch_high: 0,
        created_at_ms: UnixMillis::new(1),
        updated_at_ms: UnixMillis::new(1),
        worktree: None,
    };
    let moves = [
        (None, QueueStatus::Pending),
        (Some(QueueStatus::Pending), QueueStatus::Running),
    ];
    for (index, (previous, current)) in moves.into_iter().enumerate() {
        append_revision(
            &mut record,
            &[TransitionInput {
                work_item_id: operation(WORK),
                previous,
                current,
                reason: None,
            }],
            UnixMillis::new(2 + index as i64),
        )
        .expect("the test does not exhaust the revisions");
    }
    record.queue[0].status = QueueStatus::Running;
    record.state = State::Running;
    record
}

fn seed(session: &mut LoadedWritableSession) {
    let record = record_with_running_work();
    let capability = session
        .child_capability()
        .expect("a session trogonai opened for writing holds one");
    let mut store = Store::new(capability, session_id(CHILD));
    block_on(store.save(&record)).expect("the test files a control record");
}

fn reloaded(session: &mut LoadedWritableSession) -> Record {
    let capability = session
        .child_capability()
        .expect("a session trogonai opened for writing holds one");
    let mut store = Store::new(capability, session_id(CHILD));
    block_on(store.load()).expect("the record the test filed")
}

/// Advances `future` one step, without spawning an executor to drive it.
///
/// Nothing here ever calls the waker back: everything on this call graph
/// resolves without yielding until [`TurnPrompter::request`]'s own final
/// `.await`, the one on the answer nobody has sent yet, so one poll either
/// reaches that wait or finishes outright, and a second poll has nothing
/// to advance on its own that the first one did not already reach.
fn poll_once<F>(future: Pin<&mut F>) -> Poll<F::Output>
where
    F: std::future::Future,
{
    let waker = Waker::noop();
    let mut cx = TaskContext::from_waker(waker);
    future.poll(&mut cx)
}

#[test]
fn a_turn_with_no_child_refuses_before_asking_anybody() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, CHILD);
    let host = harness.host();
    let options = Options::default();
    let mut turn = TurnContext::new(
        &mut session,
        8,
        SessionWrite {
            options: &options,
            host: &host,
        },
        harness.tracer(),
    )
    .expect("a turn over a fresh session");

    let prompter = turn.permission_prompter();
    let response = block_on(prompter.request(request(), &call(), None, &[]));

    assert_eq!(
        response,
        Err(PromptFailed::Broken("this turn is not attached to a child".into()))
    );
}

#[test]
fn a_turn_running_no_work_refuses_before_asking_anybody() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, CHILD);
    let host = harness.host();
    let options = Options::default();
    let mut turn = TurnContext::new(
        &mut session,
        8,
        SessionWrite {
            options: &options,
            host: &host,
        },
        harness.tracer(),
    )
    .expect("a turn over a fresh session")
    .for_child(session_id(CHILD));

    let prompter = turn.permission_prompter();
    let response = block_on(prompter.request(request(), &call(), None, &[]));

    assert_eq!(
        response,
        Err(PromptFailed::Broken("this turn is running no queued work".into()))
    );
}

#[test]
fn a_registry_that_refuses_leaves_the_question_unasked() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let _parent = opened(&store, &harness, PARENT);
    let mut session = opened(&store, &harness, CHILD);
    seed(&mut session);

    let host = harness.host();
    let options = Options::default();
    let authority = fixed_host();
    let resolver = Resolver::new(&store, &authority);
    let mut registry = Registry::new(DurableRegistry::new(&store, &host));
    registry.detach_worker_routes(&harness.tracer());

    let mut turn = TurnContext::new(
        &mut session,
        8,
        SessionWrite {
            options: &options,
            host: &host,
        },
        harness.tracer(),
    )
    .expect("a turn over a fresh session")
    .for_child(session_id(CHILD))
    .running_work(WorkId::new(WORK).expect("the test names the queued work"))
    .with_live_authority(&resolver)
    .with_approval_registry(&mut registry);

    let prompter = turn.permission_prompter();
    let response = block_on(prompter.request(request(), &call(), None, &[]));

    assert_eq!(
        response,
        Err(PromptFailed::Broken("the question could not be registered".into()))
    );
}

#[test]
fn the_full_round_trip_registers_then_answers_the_question() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let _parent = opened(&store, &harness, PARENT);
    let mut session = opened(&store, &harness, CHILD);
    seed(&mut session);

    let host = harness.host();
    let options = Options::default();
    let authority = fixed_host();
    let resolver = Resolver::new(&store, &authority);
    let mut registry = Registry::new(DurableRegistry::new(&store, &host));

    let mut turn = TurnContext::new(
        &mut session,
        8,
        SessionWrite {
            options: &options,
            host: &host,
        },
        harness.tracer(),
    )
    .expect("a turn over a fresh session")
    .for_child(session_id(CHILD))
    .running_work(WorkId::new(WORK).expect("the test names the queued work"))
    .with_live_authority(&resolver)
    .with_approval_registry(&mut registry);

    let worker = Rc::clone(turn.worker_runtime());
    let tracer = Arc::clone(turn.tracer());
    // A pending permission is only ever awaited for a turn the runtime is
    // actively carrying (`WorkerRuntime::awaited_permission`); a runtime
    // nobody ever gave a prompt to has nothing running for a question to
    // belong to.
    worker
        .borrow_mut()
        .enqueue_prompt(prompt("go"), tracer.as_ref())
        .expect("an empty queue takes a prompt");
    worker
        .borrow_mut()
        .try_take_next_prompt(tracer.as_ref())
        .expect("the prompt that was just queued");

    let prompter = turn.permission_prompter();
    let call = call();

    let mut future = prompter.request(request(), &call, None, &[]);
    match poll_once(Pin::new(&mut future)) {
        Poll::Pending => {}
        Poll::Ready(result) => {
            panic!("the question should still be waiting on an answer, got {result:?}")
        }
    }

    let submitted = worker.borrow_mut().submit_permission_response(
        1,
        PromptResponse::new(PromptAnswer::Once, None),
        tracer.as_ref(),
    );
    assert_eq!(submitted, crate::worker_state::PermissionSubmissionResult::Accepted);

    match poll_once(Pin::new(&mut future)) {
        Poll::Ready(result) => {
            assert_eq!(result, Ok(PromptResponse::new(PromptAnswer::Once, None)));
        }
        Poll::Pending => {
            panic!("the answer was submitted synchronously and should resolve here")
        }
    }

    drop(future);
    drop(worker);
    drop(turn);

    let record = reloaded(&mut session);
    assert_eq!(record.queue[0].status, QueueStatus::AwaitingApproval);
    assert_eq!(record.state, State::AwaitingApproval);
}

#[test]
fn default_or_offered_grants_falls_back_to_one_built_from_the_call() {
    let grants = default_or_offered_grants(&call(), &request(), &[]);
    assert_eq!(grants, vec![grant("read_file", "read_file")]);
}

#[test]
fn default_or_offered_grants_forwards_a_nonempty_offer_unchanged() {
    let offered = vec![grant("write_file", "src/**"), grant("read_file", "**")];
    let grants = default_or_offered_grants(&call(), &request(), &offered);
    assert_eq!(grants, offered);
}

#[test]
fn map_ask_refused_names_every_arm() {
    assert_eq!(
        map_ask_refused(PermissionAskRefusedError::RequestIdExhausted),
        PromptFailed::Broken("no request number is left to ask under".into())
    );
    assert_eq!(
        map_ask_refused(PermissionAskRefusedError::RegistrationFailed),
        PromptFailed::Broken("the question could not be registered".into())
    );
    assert_eq!(
        map_ask_refused(PermissionAskRefusedError::CapacityExceeded),
        PromptFailed::Broken("no room is left to register the question".into())
    );
}

#[test]
fn map_register_approval_error_reserves_capacity_exceeded_for_a_full_registry() {
    assert_eq!(
        map_register_approval_error(RegisterApprovalError::NotRegistered(RegistryError::CapacityExceeded)),
        PermissionAskRefusedError::CapacityExceeded
    );
}

#[test]
fn map_register_approval_error_folds_every_other_cause_into_registration_failed() {
    for error in [
        RegisterApprovalError::RegistryClosed,
        RegisterApprovalError::ChildNotAttached,
        RegisterApprovalError::StaleRequest,
        RegisterApprovalError::NotRegistered(RegistryError::RegistryClosed),
        RegisterApprovalError::NotRegistered(RegistryError::RequestConflict),
        RegisterApprovalError::NotRegistered(RegistryError::RequestNotFound),
        RegisterApprovalError::NotRegistered(RegistryError::WrongChild),
        RegisterApprovalError::NotRegistered(RegistryError::StaleRequest),
        RegisterApprovalError::NotRegistered(RegistryError::CommitFailed),
    ] {
        assert_eq!(
            map_register_approval_error(error),
            PermissionAskRefusedError::RegistrationFailed
        );
    }
}
