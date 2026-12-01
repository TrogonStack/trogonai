use futures_executor::block_on;
use trogonai_harness_permissions::{PermissionRequest, PermissionRuleSet, SessionGrants, SessionPermissions};
use trogonai_harness_session::loaded_writable::LoadedWritableSession;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_subagent::approval_persistence::DurableRegistry;
use trogonai_harness_subagent::approval_registry::{Registry, RegistryError};
use trogonai_harness_subagent::authority::{
    HostAuthority, HostAuthorityInput, HostResolveError, HostResolver, Resolver,
};
use trogonai_harness_subagent::control_store::{Record, Store};
use trogonai_harness_subagent::lifecycle::State;
use trogonai_harness_subagent::queue::QueueStatus;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{SessionId, ToolName, WorkId};

use super::super::tests::{Harness, home, opened, store_in};
use super::super::{SessionWrite, TurnContext};
use super::approval_work_tests::{CHILD, PARENT, WORK, record_with_work};
use super::{OperationId, RegisterApprovalError};

/// A host that hands out the same authority to whoever asks.
///
/// What it holds is the smallest thing that resolves: the resolution has to
/// succeed before the work moves, and none of what it carries is what either
/// test is about.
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

/// Files the child's control record with its one piece of work running.
///
/// Written through the session's own hold, which is the one the turn will
/// write through, so the rollback is read back from where it was made.
fn seed(session: &mut LoadedWritableSession) -> u64 {
    let record = record_with_work(QueueStatus::Running);
    let capability = session
        .child_capability()
        .expect("a session trogonai opened for writing holds one");
    let mut store = Store::new(capability, session_id(CHILD));
    block_on(store.save(&record)).expect("the test files a control record");
    record.generation
}

fn reloaded(session: &mut LoadedWritableSession) -> Record {
    let capability = session
        .child_capability()
        .expect("a session trogonai opened for writing holds one");
    let mut store = Store::new(capability, session_id(CHILD));
    block_on(store.load()).expect("the record the test filed")
}

/// Runs one registration against a registry that is or is not taking routes.
///
/// `parent` is opened and held rather than dropped: the ancestry walk reads
/// the root's directory, and a root that is not there is refused before
/// anything moves, which would make both tests pass for the wrong reason.
fn registered(
    store: &SessionStore,
    harness: &Harness,
    session: &mut LoadedWritableSession,
    taking_routes: bool,
) -> Result<(), RegisterApprovalError> {
    let host = harness.host();
    let options = Options::default();
    let authority = fixed_host();
    let resolver = Resolver::new(store, &authority);
    let mut registry = Registry::new(DurableRegistry::new(store, &host));
    if !taking_routes {
        registry.detach_worker_routes(&harness.tracer());
    }
    let request = PermissionRequest::new(1, "read a file").expect("a question trogonai would ask");
    let mut context = TurnContext::new(
        session,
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

    block_on(context.register_approval(
        OperationId::new("approval-1").expect("the test names an approval"),
        &request,
        Vec::new(),
        UnixMillis::new(9),
    ))
}

#[test]
fn an_approval_the_registry_takes_leaves_the_work_waiting_on_a_person() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let _parent = opened(&store, &harness, PARENT);
    let mut session = opened(&store, &harness, CHILD);
    let before = seed(&mut session);

    assert_eq!(registered(&store, &harness, &mut session, true), Ok(()));

    let record = reloaded(&mut session);
    assert_eq!(record.queue[0].status, QueueStatus::AwaitingApproval);
    assert_eq!(record.state, State::AwaitingApproval);
    assert_eq!(record.generation, before + 1);
}

#[test]
fn a_registry_that_refuses_puts_the_work_back_where_it_found_it() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let _parent = opened(&store, &harness, PARENT);
    let mut session = opened(&store, &harness, CHILD);
    let before = seed(&mut session);

    assert_eq!(
        registered(&store, &harness, &mut session, false),
        Err(RegisterApprovalError::NotRegistered(RegistryError::RegistryClosed))
    );

    let record = reloaded(&mut session);
    assert_eq!(
        record.queue[0].status,
        QueueStatus::Running,
        "a turn recorded as awaiting an approval nobody registered looks fine from every \
             other angle, so the rollback is the only thing that says it is not"
    );
    assert_eq!(record.state, State::Running);
    assert_eq!(
        record.generation,
        before + 2,
        "the record has to have passed through waiting on its way back to running: an \
             identical end state reached by never moving at all would mean the registry was \
             asked about work the record still called running"
    );
}
