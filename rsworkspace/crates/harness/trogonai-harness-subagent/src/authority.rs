//! What a child's turn is actually allowed to do.
//!
//! A child does not carry its own authority. Authority belongs to the root of
//! the tree the child hangs off, and reaching a child means walking the parent
//! chain up to that root, asking the host what it currently holds, and merging
//! that with what the root wrote down. Nothing is cached: the walk happens
//! again before every tool action, because a manager can revoke a grant between
//! two calls of the same turn.
//!
//! The walk is taken twice. The first pass collects the chain and the
//! generation each record was read at; the second re-reads every one of them and
//! refuses the whole resolution if a single generation or parent moved
//! underneath. That is what makes a snapshot mean something: it is not a
//! reading of a tree that was there at some point during the walk, but of a tree
//! that was there for the whole of it. A resolution that loses the race is
//! retried, and a tree that will not hold still for three passes is refused
//! rather than answered from two runs at once.

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_mcp::access_policy::View;
use trogonai_harness_permissions::{PermissionRuleSet, SCHEMA_VERSION, SessionGrants, SessionPermissions};
use trogonai_harness_session::log::SessionOpenError;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::subagent_control::SubagentControlError;
use trogonai_harness_tooling::ReadOnlyTools;
use trogonai_harness_types::hash::{ContentHash, ContentHasher};
use trogonai_harness_types::{SessionId, ToolName};

use crate::communication::LiveAuthority;
use crate::configuration::ChildAccess;
use crate::{communication_store, control_store};

/// Typed durable reads used by authority resolution.
pub mod persistence;
use persistence::{AuthorityPersistence, NativeAuthorityPersistence};

mod constants;

use constants::{HOST_AUTHORITY_DOMAIN, LIVE_AUTHORITY_DOMAIN, MAX_ANCESTRY_DEPTH, RESOLVE_ATTEMPTS};

/// Why a child could not be given the permission mode it asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PermissionAdmissionError {
    /// The child asked to be trusted further than the parent is.
    #[error("a child may not be given more authority than its parent holds")]
    PermissionEscalation,
}

/// How far a mode goes, so that two of them can be compared.
const fn permission_rank(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::Ask => 0,
        PermissionMode::Auto => 1,
        PermissionMode::Yolo => 2,
    }
}

/// The mode a child asking for `requested` under `parent` actually runs in.
///
/// Asking for nothing inherits the parent's mode, and asking for more than the
/// parent holds is refused rather than quietly clamped: a manager that wrote
/// `yolo` under an `ask` parent meant something it cannot have, and telling it
/// so is worth more than running the child at a mode nobody asked for.
///
/// This is the policy for tool calls a model makes. A person driving the runtime by hand
/// is not a child of anything and does not come through here.
///
/// # Errors
///
/// [`PermissionAdmissionError::PermissionEscalation`] when `requested` ranks
/// above `parent`.
pub const fn admit_child_permission(
    parent: PermissionMode,
    requested: Option<PermissionMode>,
) -> Result<PermissionMode, PermissionAdmissionError> {
    let child = match requested {
        Some(mode) => mode,
        None => parent,
    };
    if permission_rank(child) > permission_rank(parent) {
        return Err(PermissionAdmissionError::PermissionEscalation);
    }
    Ok(child)
}

/// Why the authority a child's turn runs under could not be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    /// There is no control record for this child, so nothing ever attached it.
    #[error("this child is not attached to anything")]
    ChildNotAttached,
    /// The parent chain leads back to a session already on it.
    #[error("the parent chain leads back to a session already on it")]
    RelationshipCycle,
    /// The parent chain runs longer than the runtime will walk.
    #[error("the parent chain is longer than trogonai will walk")]
    GraphTooDeep,
    /// A record on the chain is not one the runtime reads.
    #[error("a record on the parent chain is not one trogonai reads")]
    InvalidControlRecord,
    /// The store holding the chain would not answer.
    #[error("the store holding the parent chain would not answer")]
    StoreUnavailable,
    /// The host has no current authority to hand down.
    #[error("the host has no current authority to hand down")]
    HostAuthorityUnavailable,
}

/// Why the host could not say what it currently holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HostResolveError {
    /// The host holds no authority for that root.
    #[error("the host has no current authority for that root")]
    Unavailable,
}

/// What a resolution ran into, including losing the race it retries.
///
/// Separate from [`ResolveError`] because a caller is never told the tree moved:
/// that is answered by walking it again, and only the outcome of the last walk
/// is anybody's business.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttemptError {
    /// The tree moved underneath the walk.
    Changed,
    /// The walk reached an answer, and the answer is a refusal.
    Failed(ResolveError),
}

impl From<ResolveError> for AttemptError {
    fn from(error: ResolveError) -> Self {
        Self::Failed(error)
    }
}

/// What a host is currently prepared to let a tree do.
///
/// It is one struct here because the fields never vary independently of each other, and because
/// a capture that omits the permission state should have to say so rather than fall off the end
/// of an argument list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAuthorityInput {
    /// The tools the tree may call.
    pub tools: Vec<ToolName>,
    /// The integration tools the tree may call.
    pub integrations: Vec<ToolName>,
    /// The rules configured for it.
    pub rules: PermissionRuleSet,
    /// What the user already approved this session.
    pub grants: SessionGrants,
    /// The rules a person confirmed during the session.
    pub permission_state: SessionPermissions,
    /// What the tree can see of MCP, where it can see any of it.
    pub mcp_view: Option<View>,
}

/// The authority a root currently holds, frozen at one moment.
///
/// Host state rather than child configuration: it is what the process running
/// the root would allow right now, and it is captured rather than borrowed so
/// that a resolution reads one version of it throughout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAuthority {
    generation: u64,
    tools: Vec<ToolName>,
    read_only_tools: ReadOnlyTools,
    integrations: Vec<ToolName>,
    rules: PermissionRuleSet,
    grants: SessionGrants,
    permission_state: SessionPermissions,
    mcp_view: Option<View>,
}

impl HostAuthority {
    /// Takes the host at its word, and works out what generation that is.
    ///
    /// The session rules are projected for a child on the way in: a child
    /// inherits every deny a person confirmed, and none of the allows, because
    /// an allow given for one session's work is not an answer about work
    /// somebody else's turn is doing.
    #[must_use]
    pub fn capture(mut input: HostAuthorityInput) -> Self {
        input.permission_state = input.permission_state.project_for_child(&[]);
        let generation = host_generation(&input);
        Self {
            generation,
            tools: input.tools,
            read_only_tools: ReadOnlyTools::none(),
            integrations: input.integrations,
            rules: input.rules,
            grants: input.grants,
            permission_state: input.permission_state,
            mcp_view: input.mcp_view,
        }
    }

    /// The same capture, knowing which tools a read-only child may keep.
    ///
    /// This is the set the host's read-only mode admits, so a read-only child
    /// reaches exactly what plan mode would. A capture that was never told
    /// keeps none, so a read-only child under a host that cannot say which
    /// tools read is offered nothing rather than everything. A name the
    /// capture does not hold is never offered: the set only narrows the
    /// captured tools at resolution and cannot add to them.
    ///
    /// The generation is left alone. The read-only set is fixed with the
    /// tool set it was configured beside, so it is already settled by the
    /// names the generation hashes, and a full child's generation stays what
    /// it was before access could be chosen.
    #[must_use]
    pub fn reading_through(mut self, read_only: ReadOnlyTools) -> Self {
        self.read_only_tools = read_only;
        self
    }

    /// What this capture is, as one number.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The session rules the capture came out holding.
    #[must_use]
    pub const fn permission_state(&self) -> &SessionPermissions {
        &self.permission_state
    }
}

/// Whoever can say what the host currently holds.
///
/// Here the implementor is its own context.
pub trait HostResolver {
    /// The authority the host holds for the tree rooted at `root_id`.
    ///
    /// # Errors
    ///
    /// [`HostResolveError::Unavailable`] when the host has none to give, which
    /// is what a root whose process has gone looks like.
    fn resolve(&self, root_id: &SessionId) -> Result<HostAuthority, HostResolveError>;
}

/// What one child's turn is allowed to do, resolved at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    child_id: SessionId,
    root_id: SessionId,
    generation: u64,
    tools: Vec<ToolName>,
    integrations: Vec<ToolName>,
    rules: PermissionRuleSet,
    grants: SessionGrants,
    permission_state: SessionPermissions,
    permission_mode: PermissionMode,
    access: ChildAccess,
    mcp_view: Option<View>,
}

impl Snapshot {
    /// Whose turn this was resolved for.
    #[must_use]
    pub const fn child_id(&self) -> &SessionId {
        &self.child_id
    }

    /// The session at the top of the tree.
    #[must_use]
    pub const fn root_id(&self) -> &SessionId {
        &self.root_id
    }

    /// What this resolution is, as one number.
    ///
    /// A caller may hold on to a snapshot only together with this: two of them
    /// that differ describe different trees, whatever else they agree on.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The rules a person confirmed, as this child inherited them.
    #[must_use]
    pub const fn permission_state(&self) -> &SessionPermissions {
        &self.permission_state
    }

    /// Which of the root's tools this child was narrowed to.
    #[must_use]
    pub const fn access(&self) -> ChildAccess {
        self.access
    }

    /// What the child can see of MCP, where it can see any of it.
    #[must_use]
    pub const fn mcp_view(&self) -> Option<&View> {
        self.mcp_view.as_ref()
    }

    /// The same view, taken out of the snapshot rather than borrowed from it.
    ///
    /// A caller that hands the view onward as its own value would otherwise
    /// have to clone it, and a `View` carries every server and every tool the
    /// child can reach. The rest of the snapshot has no reader left once the
    /// view is what was wanted, so moving it out costs nothing.
    #[must_use]
    pub fn into_mcp_view(self) -> Option<View> {
        self.mcp_view
    }

    /// This snapshot as the thing a tool call is settled against.
    #[must_use]
    pub fn view(&self) -> LiveAuthority<'_> {
        LiveAuthority {
            generation: self.generation,
            root_id: &self.root_id,
            tools: &self.tools,
            integrations: &self.integrations,
            rules: &self.rules,
            grants: &self.grants,
            permission_mode: self.permission_mode,
        }
    }
}

/// The chain one walk found, and what it was found at.
struct Ancestry {
    ids: Vec<SessionId>,
    generations: Vec<u64>,
    root: SessionId,
    permission_mode: PermissionMode,
    access: ChildAccess,
}

/// What the root wrote down about the authority it hands out.
struct Durable {
    grants: SessionGrants,
    generation: u64,
}

/// Read-only access to a child's current canonical authority.
#[async_trait::async_trait(?Send)]
pub trait AuthorityResolver {
    /// Resolve again before the child's next tool action.
    ///
    /// # Errors
    ///
    /// Returns the same ancestry, host and persistence refusals as [`Resolver::resolve`].
    async fn resolve(&self, child_id: &SessionId) -> Result<Snapshot, ResolveError>;
}

#[async_trait::async_trait(?Send)]
impl<P: AuthorityPersistence> AuthorityResolver for Resolver<'_, P> {
    async fn resolve(&self, child_id: &SessionId) -> Result<Snapshot, ResolveError> {
        Resolver::resolve(self, child_id).await
    }
}

/// Resolves what a child's turn may do, over and over.
///
/// They never vary within a resolution and never vary independently, so they are the subject
/// rather than the arguments.
pub struct Resolver<'store, P = NativeAuthorityPersistence<'store>> {
    persistence: P,
    host: &'store dyn HostResolver,
}

impl<'store> Resolver<'store> {
    /// A resolver over `sessions`, asking `host` what it currently holds.
    #[must_use]
    pub const fn new(sessions: &'store SessionStore, host: &'store dyn HostResolver) -> Self {
        Self {
            persistence: NativeAuthorityPersistence::new(sessions),
            host,
        }
    }
}

impl<'store, P: AuthorityPersistence> Resolver<'store, P> {
    /// Resolve through a capability issued for the same authoritative session scope.
    #[must_use]
    pub const fn with_persistence(persistence: P, host: &'store dyn HostResolver) -> Self {
        Self { persistence, host }
    }

    /// What `child_id` may do right now.
    ///
    /// Resolved from scratch on every call. A caller may cache the answer only
    /// together with [`Snapshot::generation`], and must resolve again before the
    /// child's next tool action.
    ///
    /// # Errors
    ///
    /// See [`ResolveError`]. A tree that keeps moving underneath the walk is
    /// refused with [`ResolveError::StoreUnavailable`] rather than answered from
    /// a chain that was never all there at once.
    pub async fn resolve(&self, child_id: &SessionId) -> Result<Snapshot, ResolveError> {
        for _ in 0..RESOLVE_ATTEMPTS {
            match self.resolve_once(child_id).await {
                Ok(snapshot) => return Ok(snapshot),
                Err(AttemptError::Changed) => continue,
                Err(AttemptError::Failed(error)) => return Err(error),
            }
        }
        Err(ResolveError::StoreUnavailable)
    }

    async fn resolve_once(&self, child_id: &SessionId) -> Result<Snapshot, AttemptError> {
        let ancestry = self.walk_ancestry(child_id).await?;
        let host = self
            .host
            .resolve(&ancestry.root)
            .map_err(|HostResolveError::Unavailable| ResolveError::HostAuthorityUnavailable)?;
        let durable = self.durable_authority(&ancestry.root).await?;
        self.validate_ancestry_snapshot(&ancestry.ids, &ancestry.generations)
            .await?;

        let generation = authority_generation(
            child_id,
            &ancestry.root,
            &ancestry.generations,
            host.generation,
            durable.generation,
            ancestry.access,
        );
        let grants = merge_grants(&host.grants, &durable.grants);
        // A read-only child keeps only the tools the host's read-only mode
        // admits, and loses every integration tool and the MCP view with them:
        // an MCP tool's risk is whatever its server says, which nothing here
        // can check, so it is treated as able to change anything. Dropping the
        // view rather than emptying it is what an authority with no MCP at all
        // already looks like.
        let (tools, integrations, mut mcp_view) = match ancestry.access {
            ChildAccess::Full => (host.tools, host.integrations, host.mcp_view),
            ChildAccess::ReadOnly => (
                host.tools
                    .into_iter()
                    .filter(|tool| host.read_only_tools.contains(tool))
                    .collect(),
                Vec::new(),
                None,
            ),
        };
        if let Some(view) = mcp_view.as_mut() {
            let parent_id = ancestry.ids.get(1).unwrap_or(&ancestry.root);
            rebind_mcp_view_ownership(view, child_id, parent_id);
        }
        Ok(Snapshot {
            child_id: child_id.clone(),
            root_id: ancestry.root,
            generation,
            tools: clone_tools_without_subagent(tools),
            integrations,
            rules: host.rules,
            grants,
            permission_state: host.permission_state,
            permission_mode: ancestry.permission_mode,
            access: ancestry.access,
            mcp_view,
        })
    }

    /// Walks from `child_id` up to the root it hangs off.
    ///
    /// The mode is taken from the child's own record and from nowhere else: an
    /// ancestor's mode says what it was allowed to give, not what it gave.
    async fn walk_ancestry(&self, child_id: &SessionId) -> Result<Ancestry, ResolveError> {
        let mut ids: Vec<SessionId> = Vec::new();
        let mut generations: Vec<u64> = Vec::new();
        let mut current = child_id.clone();
        let mut permission_mode = PermissionMode::Yolo;
        let mut access = ChildAccess::Full;

        for depth in 0..MAX_ANCESTRY_DEPTH {
            if ids.contains(&current) {
                return Err(ResolveError::RelationshipCycle);
            }
            ids.push(current.clone());
            match self.load_control(&current).await? {
                Some(record) => {
                    if depth == 0 {
                        permission_mode = record.configuration.permission_mode;
                    }
                    // Unlike the mode, access is taken from every child on
                    // the chain: an ancestor narrowed to reading cannot have
                    // handed anything more down, so any one of them narrowing
                    // narrows this child too.
                    access = access.narrowest(record.configuration.access);
                    generations.push(record.generation);
                    if let Some(parent_id) = record.parent_id {
                        current = parent_id;
                        continue;
                    }
                }
                None if depth == 0 => return Err(ResolveError::ChildNotAttached),
                None => {}
            }
            return Ok(Ancestry {
                ids,
                generations,
                root: current,
                permission_mode,
                access,
            });
        }
        Err(ResolveError::GraphTooDeep)
    }

    /// Reads the chain again, and refuses it if any of it moved.
    ///
    /// The last id on the chain is allowed to have no record, because the root
    /// of a tree is a session rather than a child; every other absence, every
    /// generation that does not match, and every parent that now points
    /// somewhere else means the walk read two different trees.
    async fn validate_ancestry_snapshot(&self, ids: &[SessionId], generations: &[u64]) -> Result<(), AttemptError> {
        if ids.is_empty() || generations.len() > ids.len() || ids.len() - generations.len() > 1 {
            return Err(AttemptError::Changed);
        }
        for (index, id) in ids.iter().enumerate() {
            let record = self.load_control(id).await?;
            if index >= generations.len() {
                if record.is_some() || index + 1 != ids.len() {
                    return Err(AttemptError::Changed);
                }
                continue;
            }
            let Some(record) = record else {
                return Err(AttemptError::Changed);
            };
            if record.generation != generations[index] {
                return Err(AttemptError::Changed);
            }
            if record.parent_id.as_ref() != ids.get(index + 1) {
                return Err(AttemptError::Changed);
            }
        }
        Ok(())
    }

    async fn load_control(&self, id: &SessionId) -> Result<Option<control_store::Record>, ResolveError> {
        self.persistence.load_control(id).await
    }

    async fn durable_authority(&self, root: &SessionId) -> Result<Durable, ResolveError> {
        let value = self.persistence.load_authority(root).await?;
        Ok(Durable {
            grants: value.grants,
            generation: value.generation,
        })
    }
}

/// The host's tool list with delegation and the run's contract removed.
///
/// A child may not delegate through the tool that creates children, and may not
/// change the task contract its parent's run is held to; the host still carries
/// both for the root's own turns.
fn clone_tools_without_subagent(tools: Vec<ToolName>) -> Vec<ToolName> {
    tools
        .into_iter()
        .filter(|tool| !matches!(tool.as_str(), "subagent" | "task_contract"))
        .collect()
}

/// Points a captured MCP view at the child it was resolved for.
///
/// The host captured the view as the root's, and the child is the one about to
/// use it. What the view holds does not change: only who is on record as
/// holding it, which is what an MCP call is checked against.
fn rebind_mcp_view_ownership(view: &mut View, owner_id: &SessionId, parent_id: &SessionId) {
    view.owner_id = owner_id.as_str().to_owned();
    view.parent_id = parent_id.as_str().to_owned();
}

/// What the host holds and what the root wrote down, as one set.
///
/// The host's grants go in whole, in order, and a durable grant joins them only
/// if that exact pair is not already there. Overlap is not a duplicate: two
/// grants can each cover something the other does not, and dropping the narrower
/// one would change what a later prompt offers to widen.
fn merge_grants(host: &SessionGrants, durable: &SessionGrants) -> SessionGrants {
    let mut merged = host.clone();
    for grant in durable.grants() {
        merged.allow(grant.clone());
    }
    merged
}

/// What a capture of the host's authority is, as one number.
fn host_generation(input: &HostAuthorityInput) -> u64 {
    let mut hasher = ContentHasher::new();
    hasher.update(HOST_AUTHORITY_DOMAIN);
    hash_integer(&mut hasher, input.tools.len() as u64);
    for tool in &input.tools {
        hash_string(&mut hasher, tool.as_str());
    }
    hash_integer(&mut hasher, input.integrations.len() as u64);
    for integration in &input.integrations {
        hash_string(&mut hasher, integration.as_str());
    }
    hash_integer(&mut hasher, input.rules.rules().len() as u64);
    for rule in input.rules.rules() {
        hash_string(&mut hasher, rule.permission.as_str());
        hash_string(&mut hasher, rule.pattern.as_str());
        hash_string(&mut hasher, rule.action.label());
    }
    hash_integer(&mut hasher, input.grants.grants().len() as u64);
    for grant in input.grants.grants() {
        hash_string(&mut hasher, grant.permission.as_str());
        hash_string(&mut hasher, grant.pattern.as_str());
    }
    hash_integer(&mut hasher, u64::from(SCHEMA_VERSION));
    hash_integer(&mut hasher, input.permission_state.next_generation().get());
    hash_integer(&mut hasher, input.permission_state.rules().len() as u64);
    for rule in input.permission_state.rules() {
        hash_integer(&mut hasher, rule.id().get().get());
        hash_string(&mut hasher, rule.key().kind().label());
        hash_bytes(&mut hasher, rule.key().canonical().as_bytes());
        hash_string(&mut hasher, rule.decision().label());
        hash_integer(&mut hasher, rule.generation().get());
    }
    if let Some(view) = &input.mcp_view {
        hash_integer(&mut hasher, view.runtime_generation);
        hash_string(&mut hasher, &view.owner_id);
        hash_string(&mut hasher, &view.parent_id);
        hash_integer(&mut hasher, u64::from(view.features_visible));
        for server in &view.servers {
            hash_string(&mut hasher, &server.name);
            hash_string(&mut hasher, server.source.label());
            hash_string(&mut hasher, server.scope.label());
            hash_integer(&mut hasher, server.connection_generation);
            hash_integer(&mut hasher, server.catalog_generation);
            hash_integer(&mut hasher, server.auth_generation);
        }
        for tool in &view.tools {
            hash_string(&mut hasher, &tool.name);
            hash_string(&mut hasher, &tool.server_name);
        }
    }
    if input
        .grants
        .grants()
        .iter()
        .any(|grant| !grant.target_matching.is_pattern())
    {
        hasher.update(b"trogonai.session-grant.literal-targets.v1\0");
        for (index, grant) in input.grants.grants().iter().enumerate() {
            if !grant.target_matching.is_pattern() {
                hash_integer(&mut hasher, index as u64);
            }
        }
    }
    leading_u64(&hasher.finish())
}

/// What one resolution is, as one number.
///
/// Never zero, so that a caller may keep zero for a snapshot it has not taken
/// yet.
fn authority_generation(
    child_id: &SessionId,
    root_id: &SessionId,
    relationship_generations: &[u64],
    host_generation: u64,
    durable_generation: u64,
    access: ChildAccess,
) -> u64 {
    let mut hasher = ContentHasher::new();
    hasher.update(LIVE_AUTHORITY_DOMAIN);
    hash_string(&mut hasher, child_id.as_str());
    hash_string(&mut hasher, root_id.as_str());
    hash_integer(&mut hasher, host_generation);
    hash_integer(&mut hasher, durable_generation);
    for generation in relationship_generations {
        hash_integer(&mut hasher, *generation);
    }
    // The same host and chain resolve to fewer tools for a read-only child,
    // so the two must not claim one generation. Full access adds nothing, so
    // a generation taken before access could be chosen is still the same.
    if !access.is_full() {
        hasher.update(b"access\0");
        hash_string(&mut hasher, access.label());
    }
    match leading_u64(&hasher.finish()) {
        0 => 1,
        value => value,
    }
}

/// What a hold on a session's subagent branch could not be given for.
fn map_open(error: SubagentControlError) -> ResolveError {
    match error {
        SubagentControlError::Open(SessionOpenError::NotFound) | SubagentControlError::Candidate(_) => {
            ResolveError::ChildNotAttached
        }
        _ => ResolveError::StoreUnavailable,
    }
}

/// What a control record could not be read for.
fn map_control(error: control_store::LoadError) -> ResolveError {
    match error {
        control_store::LoadError::NotFound => ResolveError::ChildNotAttached,
        control_store::LoadError::Invalid | control_store::LoadError::UnsupportedSchema(_) => {
            ResolveError::InvalidControlRecord
        }
        control_store::LoadError::TooLarge | control_store::LoadError::Child(_) => ResolveError::StoreUnavailable,
    }
}

/// What a communication record could not be read for.
///
/// A root that has never been written to is not a refusal, and does not reach
/// here: the store answers that with nothing at all.
fn map_communication(error: communication_store::LoadError) -> ResolveError {
    match error {
        communication_store::LoadError::Invalid | communication_store::LoadError::UnsupportedSchema(_) => {
            ResolveError::InvalidControlRecord
        }
        _ => ResolveError::StoreUnavailable,
    }
}

/// The first eight bytes of a digest, as one number.
fn leading_u64(digest: &ContentHash) -> u64 {
    let leading: [u8; 8] = digest.as_bytes()[..8]
        .try_into()
        .expect("a digest is thirty-two bytes long");
    u64::from_le_bytes(leading)
}

/// Text, length first so that two fields cannot run together.
fn hash_string(hasher: &mut ContentHasher, value: &str) {
    hash_bytes(hasher, value.as_bytes());
}

/// Bytes, length first so that two fields cannot run together.
fn hash_bytes(hasher: &mut ContentHasher, value: &[u8]) {
    hash_integer(hasher, value.len() as u64);
    hasher.update(value);
}

/// A number, always eight bytes and always the same way round.
fn hash_integer(hasher: &mut ContentHasher, value: u64) {
    hasher.update(&value.to_le_bytes());
}

#[cfg(test)]
mod tests;
