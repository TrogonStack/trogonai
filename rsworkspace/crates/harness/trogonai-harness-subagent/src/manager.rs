//! What actually runs a subagent tree: create, message, reparent, inspect.
//!
//! Every other module in this crate describes a piece of a subagent. This one
//! is the only place where those pieces are put together and written down. A
//! call arrives as a validated command, the manager takes the locks the command
//! needs in an order the whole tree agrees on, reads the records under those
//! locks, decides what those records should become, and commits. Nothing here
//! decides anything a caller did not ask for, and nothing here answers from a
//! record it did not hold a lock over.
//!
//! - [`failure`] is the closed list of ways a call can fail to do what it was
//!   asked, and the translations into it from every store the manager talks to.
//! - `locks` is the ancestry walk: which records a change has to hold, in
//!   which order, and what those records say about who may ask for it.
//! - [`mutation`] is every command that changes a record: what the record
//!   should become, and getting that written down exactly once.

pub mod failure;
pub mod inspection;
pub(crate) mod locks;
pub mod mutation;
pub mod tree;

use trogonai_harness_permissions::root_context::RootUserContext;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{SessionId, SubagentId};

use crate::control_store::Record;
use crate::name::OperationId;
use crate::operation::{OperationReceipt, ReceiptIdentity};
use crate::text::RootUserEvidence;

pub use failure::{Failure, FailureCode};
pub use inspection::Inspection;

mod constants;

use constants::{MAX_ANCESTRY_DEPTH, TRACE_SCOPE};

/// What lets a caller move a child from one parent to another.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RelationshipAuthorization {
    /// Nothing does, so a call that needs one is refused.
    #[default]
    None,
    /// The caller is the parent, which is authority enough.
    Direct,
    /// Somebody answered an approval, named here.
    Approval(OperationId),
}

/// What lets a caller act on a child that is not its own.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TargetAuthorization {
    /// Nothing does, so only the caller's own children may be reached.
    #[default]
    None,
    /// The caller and the target hang off the same root, named here.
    AttachedToRoot(SessionId),
}

/// Which issuance domain a caller was admitted under.
///
/// One optional pair instead, so the half-set case that refusal exists for cannot be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AdmittedIdentity {
    /// The domain the operation id was issued in.
    pub identity: ReceiptIdentity,
    /// Whether the issuer has since admitted this operation as one of its own.
    pub admitted: bool,
}

/// Who is asking, on whose behalf, and what they were already allowed.
///
/// Everything a manager call needs that is not in the command itself. It is
/// assembled by whoever admitted the call, never by the manager, which is what
/// keeps the manager from deciding its own authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    /// The session making the call.
    pub actor_id: SessionId,
    /// What the person at the top of the tree was working towards.
    pub root_user_intent_context: Option<RootUserContext>,
    /// What that person actually said, in their own words.
    pub root_user_evidence: Option<RootUserEvidence>,
    /// What this call is called, for a caller that may ask twice.
    pub operation_id: Option<OperationId>,
    /// Which issuance domain that name belongs to.
    pub operation_identity: Option<AdmittedIdentity>,
    /// The child this call is allowed to have brought into being.
    pub created_child_id: Option<SessionId>,
    /// The worktree that child was given, when it asked to be isolated.
    ///
    /// Carried here rather than on the command because it is what the runtime
    /// made for the call, not what the model asked for, and a replay of the
    /// same command must hash the same whatever worktree it lands on.
    pub created_child_worktree: Option<crate::child_worktree::ChildWorktree>,
    /// What the parent's repository looked like when the caller already read
    /// it for an isolated create, so the create does not read it again.
    ///
    /// The caller reads it first to refuse an isolation it cannot give with
    /// the reason, before anything about the call is saved.
    pub worktree_plan: Option<trogonai_harness_workspace::worktree::WorktreePlan>,
    /// The generation the caller read the record at.
    pub expected_generation: Option<u64>,
    /// What lets this caller move the child.
    pub relationship_authorization: RelationshipAuthorization,
    /// What lets this caller reach a child that is not its own.
    pub target_authorization: TargetAuthorization,
    /// When the call was made.
    pub timestamp_ms: UnixMillis,
}

impl Context {
    /// A call by that session at that moment, with nothing else granted.
    #[must_use]
    pub const fn new(actor_id: SessionId, timestamp_ms: UnixMillis) -> Self {
        Self {
            actor_id,
            root_user_intent_context: None,
            root_user_evidence: None,
            operation_id: None,
            operation_identity: None,
            created_child_id: None,
            created_child_worktree: None,
            worktree_plan: None,
            expected_generation: None,
            relationship_authorization: RelationshipAuthorization::None,
            target_authorization: TargetAuthorization::None,
            timestamp_ms,
        }
    }
}

/// Somebody told about every control record this manager commits.
///
/// One trait instead, which is the same pair with the cast gone.
pub trait Publisher {
    /// Says that this record has just been written.
    fn publish(&self, record: &Record);
}

/// What a manager was built with.
///
/// There is no counterpart here, and an earlier version of this doc claimed those options
/// "belong to the store", which was wrong: [`SessionStore`] does not hold them either. Nothing
/// this manager does reads them. Every control record it opens goes through a capability that
/// takes no options at all, so a field here would be one nothing reads.
///
/// They are real, though, and they matter: they carry a child's lock deadline
/// and compaction threshold, so defaulting them would quietly change both.
/// They travel on the one path that actually starts a child's log, as
/// `ChildSessionStart` handed to `trogonai_harness_agent`'s tool-host `Runtime` at
/// construction. Anything else that comes to need them should take them the
/// same way, from whoever built it, rather than reaching for a manager field.
#[derive(Default)]
pub struct Options<'publisher> {
    /// Who to tell about every commit, when somebody is listening.
    pub publisher: Option<&'publisher dyn Publisher>,
}

impl std::fmt::Debug for Options<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Options")
            .field("publisher", &self.publisher.is_some())
            .finish()
    }
}

/// The one thing that changes a subagent tree.
pub struct Manager<'sessions> {
    /// Where every session in the tree is read from and written to.
    backend: &'sessions dyn crate::manager_persistence::ManagerPersistence,
    /// What this manager was built with.
    options: Options<'sessions>,
}

impl<'sessions> Manager<'sessions> {
    /// A manager over those sessions, telling nobody about its commits.
    #[must_use]
    pub fn new(sessions: &'sessions SessionStore) -> Self {
        Self {
            backend: sessions,
            options: Options::default(),
        }
    }

    /// A manager over those sessions, built with those options.
    #[must_use]
    pub const fn with_options(sessions: &'sessions SessionStore, options: Options<'sessions>) -> Self {
        Self {
            backend: sessions,
            options,
        }
    }
    /// Instantiate from one host-issued local backend family.
    #[must_use]
    pub fn with_backend(
        backend: &'sessions dyn crate::manager_persistence::ManagerPersistence,
        options: Options<'sessions>,
    ) -> Self {
        Self { backend, options }
    }
}

/// What a manager call did, when it did anything.
///
/// A call through this manager either changes something or reads something, so the answer is
/// one of two shapes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Execution {
    /// A change went through, under this receipt.
    Receipt(OperationReceipt),
    /// A read went through, and this is what it saw.
    ///
    /// Boxed because an inspection is several times the size of the other arm,
    /// and every mutation would otherwise carry that width for nothing.
    Inspection(Box<Inspection>),
}

/// The same identifier, read as a child rather than as a session.
#[expect(
    clippy::expect_used,
    reason = "a session id and a subagent id are checked by the same rule, so every one of either is the other"
)]
pub(crate) fn as_child(session_id: &SessionId) -> SubagentId {
    SubagentId::new(session_id.as_str()).expect("a session names a directory, and so does a child of one")
}

/// The same identifier, read as a session rather than as a child.
#[expect(
    clippy::expect_used,
    reason = "a session id and a subagent id are checked by the same rule, so every one of either is the other"
)]
pub(crate) fn as_session(child_id: &SubagentId) -> SessionId {
    SessionId::new(child_id.as_str()).expect("a child of a session names a directory, and so does a session")
}

impl std::fmt::Debug for Manager<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Manager").finish_non_exhaustive()
    }
}
