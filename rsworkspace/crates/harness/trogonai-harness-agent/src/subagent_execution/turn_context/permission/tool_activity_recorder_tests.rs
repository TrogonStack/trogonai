use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_permissions::{PermissionRuleSet, SessionGrants, SessionPermissions};
use trogonai_harness_session::child_store::{Mode as ChildMode, SessionChildCapability};
use trogonai_harness_session::loaded_writable::LoadedWritableSession;
use trogonai_harness_session::log::Options;
use trogonai_harness_subagent::authority::{
    HostAuthority, HostAuthorityInput, HostResolveError, HostResolver, Resolver,
};
use trogonai_harness_subagent::communication::DeliveryPayload;
use trogonai_harness_subagent::control_store;
use trogonai_harness_subagent::queue::QueueStatus;
use trogonai_harness_types::{SessionId, ToolCallId, ToolName, WorkId};

use super::super::SessionWrite;
use super::super::tests::{Harness, home, opened, store_in};
use super::approval_work_tests::{CHILD, PARENT, WORK, record_with_work};
use super::{RecordActivityError, SeamPhase, ToolActivityPhase, TurnContext};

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

fn session_id(id: &str) -> SessionId {
    SessionId::new(id).expect("the test names a session")
}

/// A hold on a directory of its own, distinct from the child's session
/// directory: the same separation [`Owner::run_one`] keeps between the
/// control capability and the communication capability it opens beside
/// it.
///
/// [`Owner::run_one`]: crate::subagent_execution::owner::Owner::run_one
fn capability() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    block_on(SessionChildCapability::init(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/child-activity",
        ChildMode::Writable,
    ))
    .expect("a session directory trogonai may hold")
}

fn call() -> ToolCallId {
    ToolCallId::new("q-call").expect("the test names a call")
}

fn tool() -> ToolName {
    ToolName::new("read").expect("the test names a tool")
}

/// Files the child's control record so the ancestry walk
/// [`TurnContext::resolve_live_authority`] runs has a root to find.
fn seed(session: &mut LoadedWritableSession) {
    let record = record_with_work(QueueStatus::Running);
    let capability = session
        .child_capability()
        .expect("a session trogonai opened for writing holds one");
    let mut store = control_store::Store::new(capability, session_id(CHILD));
    block_on(store.save(&record)).expect("the test files a control record");
}

#[test]
fn a_running_turn_builds_a_recorder_that_files_its_first_report() {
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
    let context = TurnContext::new(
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
    .with_live_authority(&resolver);

    let recorder = block_on(context.tool_activity_recorder(capability()))
        .expect("a running turn with a resolvable authority builds a recorder");

    block_on(recorder.try_record(&call(), &tool(), SeamPhase::Started)).expect("the report is filed");

    let mut given_back = recorder.into_capability().expect("the hold comes back");
    let communication = given_back.as_mut();
    let ledger = block_on(communication.load_optional())
        .expect("the record reads back")
        .expect("the recorder filed one");
    let deliveries = ledger.deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].source_id, session_id(CHILD));
    assert_eq!(deliveries[0].target_id, session_id(PARENT));
    assert!(matches!(deliveries[0].payload, DeliveryPayload::ToolActivity(_)));
}

#[test]
fn a_turn_with_no_child_refuses_to_hand_out_a_recorder() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, CHILD);
    let host = harness.host();
    let options = Options::default();
    let context = TurnContext::new(
        &mut session,
        8,
        SessionWrite {
            options: &options,
            host: &host,
        },
        harness.tracer(),
    )
    .expect("a turn over a fresh session");

    let result = block_on(context.tool_activity_recorder(capability()));

    assert!(matches!(result, Err(RecordActivityError::ChildNotAttached)));
}

#[test]
fn a_turn_with_no_running_work_refuses_to_hand_out_a_recorder() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, CHILD);
    let host = harness.host();
    let options = Options::default();
    let context = TurnContext::new(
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

    let result = block_on(context.tool_activity_recorder(capability()));

    assert!(matches!(result, Err(RecordActivityError::StaleRequest)));
}

/// Pins the claim in [`TurnContext::tool_activity_recorder`]'s doc
/// comment that the returned recorder does not borrow `self`.
///
/// This only compiles because `recorder`'s lifetime is `'session`, not
/// tied to the `&self` used to build it: the `&mut self` call below is
/// taken while `recorder` is still alive and is used again afterward,
/// which is exactly the shape the pending `agent_adapter::run` assembly
/// needs. If `tool_activity_recorder`'s return type were ever elided to
/// `&self`'s lifetime, or [`SessionWrite`] stopped deriving `Copy`, this
/// test would fail to *compile* -- "cannot borrow `context` as mutable
/// because it is also borrowed as immutable" -- rather than fail an
/// assertion, which is the point: the property under test has no
/// runtime representation to assert on.
#[test]
fn the_recorder_does_not_borrow_the_turn_it_was_read_from() {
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
    let mut context = TurnContext::new(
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
    .with_live_authority(&resolver);

    let recorder = block_on(context.tool_activity_recorder(capability()))
        .expect("a running turn with a resolvable authority builds a recorder");

    block_on(context.record_tool_activity(&call(), &tool(), ToolActivityPhase::Started))
        .expect("the turn can still be mutably borrowed while the recorder is live");

    block_on(recorder.try_record(&call(), &tool(), SeamPhase::Started))
        .expect("the recorder is still usable after that mutable borrow ended");
}
