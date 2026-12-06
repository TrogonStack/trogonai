use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::durable_state::RecoveryCheckpoint;
use trogonai_harness_session::loaded_writable::LoadedWritableSession;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_subagent::authority::{HostAuthority, HostResolveError, HostResolver, Resolver};
use trogonai_harness_subagent::configuration::Configuration;
use trogonai_harness_subagent::control_store::{Record, Store};
use trogonai_harness_subagent::lifecycle::{Mode, State};
use trogonai_harness_subagent::name::SubagentName;
use trogonai_harness_subagent::notification::{NotificationPolicy, NotificationPolicyInput};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use super::constants::{MAX_HISTORY_TURNS, PARENT, SESSION};
use super::tests::{Harness, home, opened, store_in};
use super::{SessionWrite, TurnContext};

/// The checkpoint this file's own tests use.
///
/// Re-exported rather than written a second time: a checkpoint whose fields
/// disagree with the one `set_recovery_checkpoint` is already tested
/// against here is not one the runtime could have left behind, and two notions of
/// that in one crate is where they start to drift.
pub(crate) use super::tests::checkpoint;

fn session_id(id: &str) -> SessionId {
    SessionId::new(id).expect("the fixture names a session")
}

/// A host that hands back the same authority however it is asked.
struct FixedHost(HostAuthority);

impl HostResolver for FixedHost {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Ok(self.0.clone())
    }
}

/// One writable session, with everything it was opened against kept alive.
pub(crate) struct RunningTurn {
    harness: Harness,
    session: LoadedWritableSession,
    authority: Option<HostAuthority>,
    store: SessionStore,
    _parent: LoadedWritableSession,
    _home: Arc<MemoryPrivateDir>,
}

impl RunningTurn {
    /// Opens a fresh session with nothing written to it yet.
    #[must_use]
    pub(crate) fn new() -> Self {
        let home = home();
        let store = store_in(&home);
        let harness = Harness::new();
        let parent = opened(&store, &harness, PARENT);
        let session = opened(&store, &harness, SESSION);
        Self {
            harness,
            session,
            authority: None,
            store,
            _parent: parent,
            _home: home,
        }
    }

    /// The same fixture, whose turn can say what its child may do.
    ///
    /// Three things have to be true together before
    /// [`TurnContext::resolve_live_authority`] answers anything, and a
    /// builder doing fewer than all three would hand back a turn that
    /// refuses for a reason no test asked about: a resolver has to be
    /// installed, the turn has to be attached to a child, and that child
    /// needs a control record for the walk up to its root to find. This
    /// does all three.
    ///
    /// `mode` is asked for rather than chosen here because the resolved
    /// snapshot's sandbox backend is derived from it. A fixture that fixed
    /// it at [`PermissionMode::Yolo`] would hand back the most permissive
    /// backend there is without saying so.
    ///
    /// # Panics
    ///
    /// If the control record cannot be filed, which for a session this
    /// fixture just opened means the fixture is broken rather than the
    /// test.
    #[must_use]
    pub(crate) fn with_live_authority(mut self, authority: HostAuthority, mode: PermissionMode) -> Self {
        self.attach(mode);
        self.authority = Some(authority);
        self
    }

    /// Files the control record that makes this session somebody's child.
    ///
    /// Written here rather than borrowed from the record fixture the
    /// approval tests use, which carries a queue and a replayed event
    /// history built for those tests and would put this child in the middle
    /// of a piece of work nothing reaching for a live authority asked for.
    fn attach(&mut self, mode: PermissionMode) {
        let record = Record {
            child_id: session_id(SESSION),
            generation: 0,
            parent_id: Some(session_id(PARENT)),
            mode: Mode::Persistent,
            configuration: Configuration {
                name: SubagentName::new("research").expect("a subagent name"),
                model: None,
                effort: None,
                permission_mode: mode,
                notifications: NotificationPolicy::validated(NotificationPolicyInput::default())
                    .expect("a notification policy"),
                access: trogonai_harness_subagent::ChildAccess::Full,
                isolation: trogonai_harness_subagent::ChildIsolation::Shared,
            },
            state: State::Idle,
            archived_from: None,
            queue: Vec::new(),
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
            updated_at_ms: UnixMillis::new(2),
            worktree: None,
        };
        let capability = self
            .session
            .child_capability()
            .expect("a session trogonai opened for writing holds one");
        let mut store = Store::new(capability, session_id(SESSION));
        block_on(store.save(&record)).expect("a control record the store takes");
    }

    /// Runs `use_turn` against a turn over that session.
    ///
    /// # Panics
    ///
    /// If the session cannot have a turn opened over it, which for a
    /// session this fixture just opened would mean the fixture is broken
    /// rather than the test.
    pub(crate) fn with_turn<T>(&mut self, use_turn: impl FnOnce(&mut TurnContext<'_>) -> T) -> T {
        let host = self.harness.host();
        let options = Options::default();
        let write = SessionWrite {
            options: &options,
            host: &host,
        };
        let installed = self.authority.clone().map(FixedHost);
        let resolver = installed
            .as_ref()
            .map(|host_authority| Resolver::new(&self.store, host_authority));
        let mut turn = TurnContext::new(&mut self.session, MAX_HISTORY_TURNS, write, self.harness.tracer())
            .expect("a turn over a fresh session");
        if let Some(resolver) = resolver.as_ref() {
            turn = turn.for_child(session_id(SESSION)).with_live_authority(resolver);
        }
        use_turn(&mut turn)
    }

    /// Moves the clock every write through this fixture is stamped with.
    pub(crate) fn advance(&self, by: Duration) {
        self.harness.advance(by);
    }

    /// What the session itself says its checkpoint is now.
    ///
    /// Read off the session rather than off the turn, so a test asserting
    /// on it is asserting that the write left the turn rather than that the
    /// turn remembers being asked.
    #[must_use]
    pub(crate) fn stored_checkpoint(&self) -> Option<RecoveryCheckpoint> {
        self.session.state().recovery_checkpoint.clone()
    }
}
