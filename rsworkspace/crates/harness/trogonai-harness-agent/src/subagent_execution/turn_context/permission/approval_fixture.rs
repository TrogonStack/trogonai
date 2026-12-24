use super::super::tests::{Harness, home, opened, store_in};
use super::approval_work_tests::{CHILD, PARENT, WORK, record_with_work};
use super::{OperationId, PromptResponse};
use async_trait::async_trait;
use futures_executor::block_on;
use std::cell::Cell;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;
use trogonai_harness_permissions::PermissionRequest;
use trogonai_harness_session::loaded_writable::LoadedWritableSession;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::approval_persistence::DurableRegistry;
use trogonai_harness_subagent::approval_registry::{
    ApprovalCommit, ApprovalWaiter, PersistenceError, Registry, ResponseSubmission, ToolRegistration,
};
use trogonai_harness_subagent::communication::ApprovalStatus;
use trogonai_harness_subagent::communication_store;
use trogonai_harness_subagent::control_store::Store;
use trogonai_harness_subagent::queue::QueueStatus;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

/// A waiter that counts what it was told and never speaks for anybody.
///
/// The registry needs somewhere to route an answer, and this test never
/// sends one. Counting rather than panicking is deliberate: a cancellation
/// legitimately reaches the route, and a fixture that panicked there would
/// make the arm under test look broken.
#[derive(Default)]
pub struct RecordingWaiter {
    cancellations: Cell<usize>,
}

impl RecordingWaiter {
    /// How many times the registry asked this turn to stop.
    pub fn cancellations(&self) -> usize {
        self.cancellations.get()
    }
}

impl fmt::Debug for RecordingWaiter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecordingWaiter")
    }
}

#[async_trait(?Send)]
impl ApprovalWaiter for RecordingWaiter {
    /// Runs the durable write and reports that nothing was waiting.
    ///
    /// The commit still runs, because skipping it would make this a waiter
    /// that lets an answer through without the write the real one does
    /// first, which is the one thing about this seam worth not faking.
    async fn submit_response_after_commit(
        &self,
        _expected_request_id: u64,
        _response: PromptResponse,
        commit: ApprovalCommit<'_>,
    ) -> Result<ResponseSubmission, PersistenceError> {
        commit().await?;
        Ok(ResponseSubmission::NoPending)
    }

    fn cancel_approval_turn(&self) {
        self.cancellations.set(self.cancellations.get() + 1);
    }
}

/// A real session pair whose child has one turn running and can be blocked.
///
/// Holds everything the store and the ancestry walk borrow from, so a test
/// can keep one of these alive for as long as its registry lives. The root
/// session is held rather than dropped because the walk reads its
/// directory, and a root that is not there is refused before anything else
/// is looked at, which would make a test pass for the wrong reason.
pub struct BlockedChild {
    harness: Harness,
    store: SessionStore,
    child: LoadedWritableSession,
    _root: LoadedWritableSession,
    _home: Arc<trogonai_harness_host::private_state::memory::MemoryPrivateDir>,
}

impl BlockedChild {
    /// Starts both sessions and files the child's record with work running.
    ///
    /// The record is [`super::approval_work_tests::record_with_work`], the
    /// same one this module's own tests use, because a record whose queue
    /// says a thing its events never say is not one the runtime could have left
    /// behind and a second notion of that in one crate is where the two
    /// start to disagree.
    #[must_use]
    pub fn new() -> Self {
        let home = home();
        let store = store_in(&home);
        let harness = Harness::new();
        let root = opened(&store, &harness, PARENT);
        let mut child = opened(&store, &harness, CHILD);
        let record = record_with_work(QueueStatus::Running);
        let capability = child
            .child_capability()
            .expect("a session trogonai opened for writing holds one");
        let mut control = Store::new(capability, Self::child_id());
        block_on(control.save(&record)).expect("a control record trogonai could have written");
        Self {
            harness,
            store,
            child,
            _root: root,
            _home: home,
        }
    }

    /// The sessions the child and its root live in.
    #[must_use]
    pub const fn store(&self) -> &SessionStore {
        &self.store
    }

    /// The host every write through this fixture is made under.
    #[must_use]
    pub fn host(&self) -> SessionHost<'_> {
        self.harness.host()
    }

    /// The child whose approval is pending.
    #[must_use]
    pub fn child_id() -> SessionId {
        SessionId::new(CHILD).expect("the fixture names a child")
    }

    /// The session at the top of that child's tree.
    #[must_use]
    pub fn root_id() -> SessionId {
        SessionId::new(PARENT).expect("the fixture names a root")
    }

    /// Writes one tool approval down as pending and routes it to `waiter`.
    ///
    /// Goes through [`Registry::register_tool`], not through the ledger, so
    /// the approval a test later asserts on is one the production path put
    /// there.
    ///
    /// # Panics
    ///
    /// If the registry refuses, since a fixture that handed back a request
    /// id for an approval nobody registered would be worse than no fixture.
    pub fn register_pending(
        &self,
        registry: &mut Registry<DurableRegistry<'_>>,
        waiter: Rc<dyn ApprovalWaiter>,
    ) -> OperationId {
        let request = PermissionRequest::new(1, "read a file").expect("a question trogonai would ask");
        let id = OperationId::new("approval-1").expect("the fixture names an approval");
        block_on(registry.register_tool(
            self.harness.tracer().as_ref(),
            ToolRegistration {
                stable_request_id: id.clone(),
                child_id: Self::child_id(),
                root_id: Self::root_id(),
                work_id: OperationId::new(WORK).expect("the fixture names the running work"),
                request: &request,
                grants: Vec::new(),
                worker: waiter,
                timestamp_ms: UnixMillis::new(9),
            },
        ))
        .expect("a registry taking routes over a child whose work is running");
        id
    }

    /// What the child's own ledger says about `request_id` right now.
    ///
    /// Read back from the record rather than from the registry, because the
    /// registry's in-memory list drops a binding on invalidation either way
    /// and so cannot tell a retired approval from one that was never there.
    ///
    /// # Panics
    ///
    /// If the child has no ledger or no approval under that name.
    #[must_use]
    pub fn approval_status(&mut self, request_id: &OperationId) -> ApprovalStatus {
        let capability = self
            .child
            .child_capability()
            .expect("a session trogonai opened for writing holds one");
        let mut store = communication_store::Store::new(capability, Self::child_id());
        let mut ledger = block_on(store.load()).expect("the ledger the registration wrote");
        ledger
            .find_approval(request_id)
            .expect("the approval the registration wrote")
            .resolution
            .status()
    }
}
