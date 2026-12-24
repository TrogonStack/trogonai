use crate::core::trogonstack::trogonai::manager_services as manager_wit;
use crate::core::trogonstack::trogonai::relationship_records as wit;
use crate::json_object::object;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use trogonai_harness_session::durable_state::DecodeLimits;
#[cfg(test)]
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::durable_state_codec::decode_state;
#[cfg(test)]
use trogonai_harness_session::durable_state_codec::encode_state;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::prompt_history::{COMPACTION_BYTE_LIMIT, COMPACTION_RECORD_LIMIT, MAX_RECORD_BYTES};
use trogonai_harness_session::store_types::MAX_SESSION_BYTES;
#[cfg(test)]
use trogonai_harness_types::ModelId;
use trogonai_harness_types::{ContentHash, SessionId, UnixMillis};

use crate::core::trogonstack::trogonai::{
    config_store, host_tools, prompt_history, result_store, session_store, types,
};
use crate::oauth_storage::trogonstack::trogonai::oauth_store;

mod constants;
pub use constants::CONFIG_IDS;
use constants::MAX_VALUE_BYTES;

static NEXT_STORE_SCOPE: AtomicU64 = AtomicU64::new(1);

/// Host-assigned storage authority for one component embedding.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StoreScope {
    workspace: WorkspaceRoot,
    account: StoreAccountScope,
    session: StoreSessionScope,
    pub(crate) authority: crate::persistence_authority::ScopeAuthority,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct StoreAccountScope(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct StoreSessionScope(u64);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct WorkspaceStoreScope {
    account: StoreAccountScope,
    workspace: WorkspaceRoot,
}

impl StoreScope {
    /// Creates a new account and session authority for `workspace`.
    #[must_use]
    pub fn isolated(workspace: WorkspaceRoot) -> Self {
        Self {
            workspace,
            account: StoreAccountScope(next_store_scope()),
            session: StoreSessionScope(next_store_scope()),
            authority: crate::persistence_authority::ScopeAuthority::default(),
        }
    }

    /// Creates another guest session under the same account and workspace.
    #[must_use]
    pub fn new_session(&self) -> Self {
        Self {
            workspace: self.workspace.clone(),
            account: self.account,
            session: StoreSessionScope(next_store_scope()),
            authority: crate::persistence_authority::ScopeAuthority::default(),
        }
    }

    /// Creates a guest session for another authorized workspace in this account.
    #[must_use]
    pub fn in_workspace(&self, workspace: WorkspaceRoot) -> Self {
        Self {
            workspace,
            account: self.account,
            session: StoreSessionScope(next_store_scope()),
            authority: crate::persistence_authority::ScopeAuthority::default(),
        }
    }

    /// The only workspace root this embedding may name to storage.
    #[must_use]
    pub const fn workspace(&self) -> &WorkspaceRoot {
        &self.workspace
    }

    /// Bind this embedding to a root selected by the host, including on resume.
    /// Existing root bindings cannot be replaced.
    pub fn admit_root(&self, root: SessionId) -> Result<(), crate::AdmissionError> {
        self.authority.bind(root)
    }

    /// Admit an exact create operation, parent and configuration after host authorization.
    pub fn admit_child(
        &self,
        parent: SessionId,
        entry: trogonai_harness_subagent::create_store::Entry,
        configuration: trogonai_harness_subagent::configuration::Configuration,
    ) -> Result<(), crate::AdmissionError> {
        self.authority.admit_child(parent, entry, configuration)
    }

    /// Admit an exact child configuration after host permission review.
    pub fn admit_configuration(
        &self,
        id: SessionId,
        configuration: trogonai_harness_subagent::configuration::Configuration,
    ) -> Result<(), crate::AdmissionError> {
        self.authority.admit_control(id, configuration)
    }

    /// Admit the exact managed child/work selected by host orchestration.
    pub fn admit_managed(
        &self,
        child: trogonai_harness_subagent::child_state::Child,
    ) -> Result<(), crate::AdmissionError> {
        self.authority.admit_managed(child)
    }

    /// Retain grants from a trusted Always approval for subsequent canonical persistence.
    pub fn admit_always_grants(
        &self,
        grants: &[trogonai_harness_contracts::permission::SessionGrant],
    ) -> Result<(), crate::AdmissionError> {
        self.authority.admit_grants(grants)
    }

    /// Retain an exact, host-reviewed approval resolution. Consumed approvals cannot be revived.
    pub fn admit_approval(
        &self,
        approval: trogonai_harness_subagent::communication::Approval,
    ) -> Result<(), crate::AdmissionError> {
        self.authority.admit_approval(approval)
    }

    /// Retain the exact durable permission state accepted by the host's permission boundary.
    pub fn admit_permission_state(
        &self,
        id: SessionId,
        permissions: trogonai_harness_permissions::session_state::SessionPermissions,
    ) -> Result<(), crate::AdmissionError> {
        self.authority.admit_permissions(id, permissions)
    }

    pub(crate) fn account_id(&self) -> u64 {
        self.account.0
    }

    fn workspace_store_scope(&self) -> WorkspaceStoreScope {
        WorkspaceStoreScope {
            account: self.account,
            workspace: self.workspace.clone(),
        }
    }
}

fn next_store_scope() -> u64 {
    NEXT_STORE_SCOPE.fetch_add(1, Ordering::Relaxed)
}

#[expect(
    clippy::expect_used,
    reason = "a fixed absolute path is always a valid workspace root"
)]
pub(crate) fn default_store_scope() -> StoreScope {
    StoreScope::isolated(WorkspaceRoot::new("/workspace").expect("static workspace root"))
}

/// A boxed asynchronous storage operation.
pub type StorageFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Independently plugged host stores for the five WIT storage imports.
///
/// Each field is a separate slot. Mixing a custom session backend with the
/// in-memory oauth backend and an unavailable history backend is the intended
/// composition, not a special case.
#[derive(Clone)]
pub struct HostStores {
    /// `trogonstack:trogonai/session-store`.
    pub sessions: Arc<dyn SessionBackend>,
    /// `trogonstack:trogonai/oauth-store`.
    pub oauth: Arc<dyn OauthBackend>,
    /// `trogonstack:trogonai/config-store`.
    pub config: Arc<dyn ConfigBackend>,
    /// `trogonstack:trogonai/prompt-history`.
    pub history: Arc<dyn HistoryBackend>,
    /// `trogonstack:trogonai/result-store`.
    pub results: Arc<dyn ResultBackend>,
}

impl HostStores {
    /// Five independent in-memory backends. Sharing one [`HostStores`] clone
    /// shares capacity while [`StoreScope`] controls visibility; replace a
    /// single field to mix implementations.
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            sessions: Arc::new(InMemorySessionBackend::new()),
            oauth: Arc::new(InMemoryOauthBackend::new()),
            config: Arc::new(InMemoryConfigBackend::new()),
            history: Arc::new(InMemoryHistoryBackend::new()),
            results: Arc::new(InMemoryResultBackend::new()),
        }
    }

    /// Replaces only the `session-store` slot.
    #[must_use]
    pub fn with_sessions(mut self, sessions: Arc<dyn SessionBackend>) -> Self {
        self.sessions = sessions;
        self
    }

    /// Replaces only the `oauth-store` slot.
    #[must_use]
    pub fn with_oauth(mut self, oauth: Arc<dyn OauthBackend>) -> Self {
        self.oauth = oauth;
        self
    }

    /// Replaces only the `config-store` slot.
    #[must_use]
    pub fn with_config(mut self, config: Arc<dyn ConfigBackend>) -> Self {
        self.config = config;
        self
    }

    /// Replaces only the `prompt-history` slot.
    #[must_use]
    pub fn with_history(mut self, history: Arc<dyn HistoryBackend>) -> Self {
        self.history = history;
        self
    }

    /// Replaces only the `result-store` slot.
    #[must_use]
    pub fn with_results(mut self, results: Arc<dyn ResultBackend>) -> Self {
        self.results = results;
        self
    }
}

/// Persistence for `session-store`. Authorization stays on [`crate::HostPolicy`].
pub trait SessionBackend: Send + Sync + 'static {
    /// Restore host receipts for a root explicitly selected by the embedding client.
    fn application_resume(
        &self,
        _scope: StoreScope,
        _root: SessionId,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        Box::pin(async { Err(session_store::SessionError::Unavailable) })
    }
    /// Canonical pending offers for the trusted embedding client, never a guest import.
    fn application_approvals(
        &self,
        _scope: StoreScope,
    ) -> StorageFuture<'_, Result<Vec<trogonai_harness_subagent::communication::Approval>, session_store::SessionError>>
    {
        Box::pin(async { Err(session_store::SessionError::Unavailable) })
    }
    /// Apply a client answer through the canonical scheduler rather than a guest replacement.
    fn application_answer(
        &self,
        _scope: StoreScope,
        _approval: trogonai_harness_subagent::communication::Approval,
        _answer: trogonai_harness_permissions::PromptAnswer,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        Box::pin(async { Err(session_store::SessionError::Unavailable) })
    }
    /// Apply a client-confirmed permission rule against canonical state.
    fn application_permission(
        &self,
        _scope: StoreScope,
        _id: SessionId,
        _event: trogonai_harness_permissions::session_state::ConfirmedRuleEvent,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        Box::pin(async { Err(session_store::SessionError::Unavailable) })
    }

    /// Whether existing native sessions require host root admission before guest discovery.
    fn requires_root_admission(&self) -> bool {
        false
    }

    /// Start only an identity durably reserved in the authorized parent root.
    fn child_start(
        &self,
        _scope: StoreScope,
        _parent: String,
        _id: String,
        _model: Option<String>,
        _effort: Option<String>,
    ) -> StorageFuture<'_, Result<Option<Box<dyn crate::session_writers::StartupBackend>>, session_store::SessionError>>
    {
        Box::pin(async { Err(session_store::SessionError::Unavailable) })
    }

    /// List canonical resumable sessions.
    fn ordinary_list(
        &self,
        _scope: StoreScope,
        _parent: String,
        _cursor: Option<crate::core::trogonstack::trogonai::session_writers::SummaryCursor>,
        _limit: u32,
    ) -> StorageFuture<
        '_,
        Result<crate::core::trogonstack::trogonai::session_writers::SummaryPage, session_store::SessionError>,
    > {
        Box::pin(async { Err(session_store::SessionError::Unavailable) })
    }
    /// Validate durable managed admission before startup.
    fn ensure_managed(
        &self,
        _scope: StoreScope,
        _parent: String,
        _request: Vec<u8>,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        Box::pin(async { Err(session_store::SessionError::Unavailable) })
    }
    /// Issue an owned canonical writer.
    fn writer_open(
        &self,
        _scope: StoreScope,
        _parent: String,
        _id: String,
    ) -> StorageFuture<'_, Result<Box<dyn crate::WriterBackend>, session_store::SessionError>> {
        Box::pin(async { Err(session_store::SessionError::Unavailable) })
    }

    /// Execute a scoped canonical Manager operation.
    fn manager_bootstrap(
        &self,
        _scope: StoreScope,
        _parent: String,
        _id: String,
    ) -> StorageFuture<'_, Result<manager_wit::BootstrapMetadata, manager_wit::BootstrapError>> {
        Box::pin(async { Err(manager_wit::BootstrapError::OpenNotFound) })
    }
    /// Execute a scoped canonical Manager operation.
    fn manager_invalidate(
        &self,
        _scope: StoreScope,
        _parent: String,
    ) -> StorageFuture<'_, Result<(), manager_wit::InvalidateError>> {
        Box::pin(async { Err(manager_wit::InvalidateError::UnavailableNotFound) })
    }
    /// Execute a scoped canonical Manager operation.
    fn manager_history(
        &self,
        _scope: StoreScope,
        _parent: String,
        _id: String,
        _cursor: Option<String>,
        _limit: u32,
    ) -> StorageFuture<'_, Result<manager_wit::HistoryPage, manager_wit::HistoryError>> {
        Box::pin(async { Err(manager_wit::HistoryError::SessionStoreUnavailable) })
    }

    /// Execute a scoped canonical relationship operation.
    fn relationship_ensure_child(
        &self,
        _scope: StoreScope,
        _parent: String,
        _target: String,
        _child_id: String,
    ) -> StorageFuture<'_, Result<wit::EnsureResult, wit::IndexError>> {
        Box::pin(async { Err(wit::IndexError::StoreUnavailable) })
    }
    /// Execute a scoped canonical relationship operation.
    fn relationship_remove_child(
        &self,
        _scope: StoreScope,
        _parent: String,
        _target: String,
        _child_id: String,
    ) -> StorageFuture<'_, Result<bool, wit::IndexError>> {
        Box::pin(async { Err(wit::IndexError::StoreUnavailable) })
    }
    /// Execute a scoped canonical relationship operation.
    fn relationship_bump_generation(
        &self,
        _scope: StoreScope,
        _parent: String,
        _target: String,
    ) -> StorageFuture<'_, Result<u64, wit::IndexError>> {
        Box::pin(async { Err(wit::IndexError::StoreUnavailable) })
    }
    /// Execute a scoped canonical relationship operation.
    fn relationship_recover_for_query(
        &self,
        _scope: StoreScope,
        _parent: String,
        _target: String,
    ) -> StorageFuture<'_, Result<(), wit::IndexError>> {
        Box::pin(async { Err(wit::IndexError::StoreUnavailable) })
    }
    /// Execute a scoped canonical relationship operation.
    fn relationship_repair_for_query(
        &self,
        _scope: StoreScope,
        _parent: String,
        _target: String,
    ) -> StorageFuture<'_, Result<(), wit::IndexError>> {
        Box::pin(async { Err(wit::IndexError::StoreUnavailable) })
    }
    /// Execute a scoped canonical relationship operation.
    fn relationship_page(
        &self,
        _scope: StoreScope,
        _parent: String,
        _target: String,
        _cursor: Option<wit::Cursor>,
        _limit: u32,
        _scan: u32,
    ) -> StorageFuture<'_, Result<wit::CandidatePage, wit::IndexError>> {
        Box::pin(async { Err(wit::IndexError::StoreUnavailable) })
    }
    /// Execute a scoped canonical relationship operation.
    fn relationship_state(
        &self,
        _scope: StoreScope,
        _parent: String,
        _target: String,
    ) -> StorageFuture<'_, Result<wit::IndexState, wit::IndexError>> {
        Box::pin(async { Err(wit::IndexError::StoreUnavailable) })
    }
    /// Execute a scoped canonical relationship operation.
    fn relationship_candidate_at(
        &self,
        _scope: StoreScope,
        _parent: String,
        _target: String,
        _expected_generation: u64,
        _slot_index: u64,
    ) -> StorageFuture<'_, Result<Option<wit::Candidate>, wit::IndexError>> {
        Box::pin(async { Err(wit::IndexError::StoreUnavailable) })
    }
    /// Execute a scoped canonical relationship operation.
    fn relationship_lookup_slot(
        &self,
        _scope: StoreScope,
        _parent: String,
        _target: String,
        _child_id: String,
    ) -> StorageFuture<'_, Result<Option<wit::LookupResult>, wit::IndexError>> {
        Box::pin(async { Err(wit::IndexError::StoreUnavailable) })
    }
    /// Execute a scoped canonical relationship operation.
    fn relationship_migrate_legacy_page(
        &self,
        _scope: StoreScope,
        _parent: String,
        _target: String,
    ) -> StorageFuture<'_, Result<wit::MigrationStats, wit::IndexError>> {
        Box::pin(async { Err(wit::IndexError::StoreUnavailable) })
    }
    /// Execute a scoped canonical relationship operation.
    fn relationship_delivery_page(
        &self,
        _scope: StoreScope,
        _parent: String,
        _target: String,
        _limit: u32,
        _scan: u32,
    ) -> StorageFuture<'_, Result<wit::CandidatePage, wit::IndexError>> {
        Box::pin(async { Err(wit::IndexError::StoreUnavailable) })
    }
    /// Execute a scoped canonical relationship operation.
    fn relationship_advance_delivery(
        &self,
        _scope: StoreScope,
        _parent: String,
        _target: String,
        _expected_start: u64,
        _next_offset: u64,
    ) -> StorageFuture<'_, Result<(), wit::IndexError>> {
        Box::pin(async { Err(wit::IndexError::StoreUnavailable) })
    }

    /// Issue a transaction from this backend, or fail closed when unsupported.
    fn transaction_open(
        &self,
        _scope: StoreScope,
        _parent: String,
        _id: String,
        _writable: bool,
    ) -> StorageFuture<
        '_,
        Result<
            Box<dyn crate::scheduler_transactions::TransactionBackend>,
            crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError,
        >,
    > {
        Box::pin(async {
            Err(crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError::Unavailable)
        })
    }

    /// Issue a transaction from this backend, or fail closed when unsupported.
    fn transaction_scope(
        &self,
        _scope: StoreScope,
        _parent: String,
        _id: String,
        _writable: bool,
    ) -> StorageFuture<
        '_,
        Result<
            Box<dyn crate::scheduler_transactions::TransactionBackend>,
            crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError,
        >,
    > {
        Box::pin(async {
            Err(crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError::Unavailable)
        })
    }

    /// Validate an existing scoped parent and return its canonical tree root.
    /// The host retains this root; guest strings cannot select it.
    fn authority_open(
        &self,
        _scope: &StoreScope,
        _parent: String,
    ) -> StorageFuture<'_, Result<String, crate::core::trogonstack::trogonai::authority_reads::ReadError>> {
        Box::pin(async { Err(crate::core::trogonstack::trogonai::authority_reads::ReadError::Unavailable) })
    }
    /// Read a bounded canonical record after revalidating the issued tree scope.
    fn authority_read(
        &self,
        _scope: &StoreScope,
        _parent: String,
        _root: String,
        _id: String,
        _control: bool,
    ) -> StorageFuture<'_, Result<Option<Vec<u8>>, crate::core::trogonstack::trogonai::authority_reads::ReadError>>
    {
        Box::pin(async { Err(crate::core::trogonstack::trogonai::authority_reads::ReadError::Unavailable) })
    }

    /// Loads a versioned session value.
    fn session_load(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<Option<types::VersionedBytes>, session_store::SessionError>>;

    /// Commits a session value using optimistic concurrency.
    fn session_commit(
        &self,
        scope: &StoreScope,
        id: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, session_store::SessionError>>;

    /// Lists stored sessions.
    fn session_list(
        &self,
        scope: &StoreScope,
    ) -> StorageFuture<'_, Result<Vec<session_store::SessionMetadata>, session_store::SessionError>>;

    /// Removes a session.
    fn session_remove(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>>;
}

/// Persistence for `oauth-store`.
pub trait OauthBackend: Send + Sync + 'static {
    /// Loads a versioned OAuth value.
    fn oauth_load(
        &self,
        scope: &StoreScope,
        provider: String,
    ) -> StorageFuture<'_, Result<Option<types::VersionedBytes>, oauth_store::OauthStoreError>>;

    /// Commits an OAuth value using optimistic concurrency.
    fn oauth_commit(
        &self,
        scope: &StoreScope,
        provider: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, oauth_store::OauthStoreError>>;

    /// Removes an OAuth value.
    fn oauth_remove(
        &self,
        scope: &StoreScope,
        provider: String,
    ) -> StorageFuture<'_, Result<(), oauth_store::OauthStoreError>>;
}

/// Persistence for `config-store`.
pub trait ConfigBackend: Send + Sync + 'static {
    /// Loads a configuration value.
    fn config_get(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<Option<Vec<u8>>, config_store::ConfigError>>;

    /// Stores a configuration value.
    fn config_set(
        &self,
        scope: &StoreScope,
        id: String,
        value: Vec<u8>,
    ) -> StorageFuture<'_, Result<(), config_store::ConfigError>>;
}

/// Persistence for `prompt-history`.
pub trait HistoryBackend: Send + Sync + 'static {
    /// Loads the most recent prompt history entries.
    fn history_recent(
        &self,
        scope: &StoreScope,
        workspace_root: String,
        limit: u32,
    ) -> StorageFuture<'_, Result<Vec<String>, prompt_history::HistoryError>>;

    /// Appends a prompt history entry.
    fn history_append(
        &self,
        scope: &StoreScope,
        timestamp_ms: i64,
        workspace_root: String,
        text: Vec<u8>,
    ) -> StorageFuture<'_, Result<prompt_history::AppendOutcome, prompt_history::HistoryError>>;

    /// Clears prompt history for a workspace.
    fn history_clear(
        &self,
        scope: &StoreScope,
        workspace_root: String,
    ) -> StorageFuture<'_, Result<(), prompt_history::HistoryError>>;
}

/// Persistence for `result-store`.
pub trait ResultBackend: Send + Sync + 'static {
    /// Stores a result and returns its spill reference.
    fn result_put(
        &self,
        scope: &StoreScope,
        value: host_tools::ToolResult,
    ) -> StorageFuture<'_, Result<host_tools::SpillReference, result_store::ResultStoreError>>;

    /// Reads a range from a spilled result.
    fn result_read(
        &self,
        scope: &StoreScope,
        id: String,
        offset: u64,
        max_bytes: u32,
    ) -> StorageFuture<'_, Result<Vec<u8>, result_store::ResultStoreError>>;

    /// Removes a spilled result.
    fn result_remove(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<(), result_store::ResultStoreError>>;
}

/// Session slot that always reports unavailability.
#[derive(Debug, Default)]
pub struct UnavailableSessionBackend;

impl SessionBackend for UnavailableSessionBackend {
    fn session_load(
        &self,
        _scope: &StoreScope,
        _id: String,
    ) -> StorageFuture<'_, Result<Option<types::VersionedBytes>, session_store::SessionError>> {
        Box::pin(async { Err(session_store::SessionError::Unavailable) })
    }

    fn session_commit(
        &self,
        _scope: &StoreScope,
        _id: String,
        _value: Vec<u8>,
        _expected_revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, session_store::SessionError>> {
        Box::pin(async { Err(session_store::SessionError::Unavailable) })
    }

    fn session_list(
        &self,
        _scope: &StoreScope,
    ) -> StorageFuture<'_, Result<Vec<session_store::SessionMetadata>, session_store::SessionError>> {
        Box::pin(async { Err(session_store::SessionError::Unavailable) })
    }

    fn session_remove(
        &self,
        _scope: &StoreScope,
        _id: String,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        Box::pin(async { Err(session_store::SessionError::Unavailable) })
    }
}

/// OAuth slot that always reports unavailability.
#[derive(Debug, Default)]
pub struct UnavailableOauthBackend;

impl OauthBackend for UnavailableOauthBackend {
    fn oauth_load(
        &self,
        _scope: &StoreScope,
        _provider: String,
    ) -> StorageFuture<'_, Result<Option<types::VersionedBytes>, oauth_store::OauthStoreError>> {
        Box::pin(async { Err(oauth_store::OauthStoreError::Unavailable) })
    }

    fn oauth_commit(
        &self,
        _scope: &StoreScope,
        _provider: String,
        _value: Vec<u8>,
        _expected_revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, oauth_store::OauthStoreError>> {
        Box::pin(async { Err(oauth_store::OauthStoreError::Unavailable) })
    }

    fn oauth_remove(
        &self,
        _scope: &StoreScope,
        _provider: String,
    ) -> StorageFuture<'_, Result<(), oauth_store::OauthStoreError>> {
        Box::pin(async { Err(oauth_store::OauthStoreError::Unavailable) })
    }
}

/// Config slot that always reports unavailability.
#[derive(Debug, Default)]
pub struct UnavailableConfigBackend;

impl ConfigBackend for UnavailableConfigBackend {
    fn config_get(
        &self,
        _scope: &StoreScope,
        _id: String,
    ) -> StorageFuture<'_, Result<Option<Vec<u8>>, config_store::ConfigError>> {
        Box::pin(async { Err(config_store::ConfigError::Unavailable) })
    }

    fn config_set(
        &self,
        _scope: &StoreScope,
        _id: String,
        _value: Vec<u8>,
    ) -> StorageFuture<'_, Result<(), config_store::ConfigError>> {
        Box::pin(async { Err(config_store::ConfigError::Unavailable) })
    }
}

/// History slot that always reports unavailability.
#[derive(Debug, Default)]
pub struct UnavailableHistoryBackend;

impl HistoryBackend for UnavailableHistoryBackend {
    fn history_recent(
        &self,
        _scope: &StoreScope,
        _workspace_root: String,
        _limit: u32,
    ) -> StorageFuture<'_, Result<Vec<String>, prompt_history::HistoryError>> {
        Box::pin(async { Err(prompt_history::HistoryError::Unavailable) })
    }

    fn history_append(
        &self,
        _scope: &StoreScope,
        _timestamp_ms: i64,
        _workspace_root: String,
        _text: Vec<u8>,
    ) -> StorageFuture<'_, Result<prompt_history::AppendOutcome, prompt_history::HistoryError>> {
        Box::pin(async { Err(prompt_history::HistoryError::Unavailable) })
    }

    fn history_clear(
        &self,
        _scope: &StoreScope,
        _workspace_root: String,
    ) -> StorageFuture<'_, Result<(), prompt_history::HistoryError>> {
        Box::pin(async { Err(prompt_history::HistoryError::Unavailable) })
    }
}

/// Result slot that always reports unavailability.
#[derive(Debug, Default)]
pub struct UnavailableResultBackend;

impl ResultBackend for UnavailableResultBackend {
    fn result_put(
        &self,
        _scope: &StoreScope,
        _value: host_tools::ToolResult,
    ) -> StorageFuture<'_, Result<host_tools::SpillReference, result_store::ResultStoreError>> {
        Box::pin(async { Err(result_store::ResultStoreError::Unavailable) })
    }

    fn result_read(
        &self,
        _scope: &StoreScope,
        _id: String,
        _offset: u64,
        _max_bytes: u32,
    ) -> StorageFuture<'_, Result<Vec<u8>, result_store::ResultStoreError>> {
        Box::pin(async { Err(result_store::ResultStoreError::Unavailable) })
    }

    fn result_remove(
        &self,
        _scope: &StoreScope,
        _id: String,
    ) -> StorageFuture<'_, Result<(), result_store::ResultStoreError>> {
        Box::pin(async { Err(result_store::ResultStoreError::Unavailable) })
    }
}

#[derive(Clone)]
struct VersionedValue {
    value: Vec<u8>,
    revision: Vec<u8>,
    updated_at_ms: i64,
}

/// What every `session-store` backend demands of a record before keeping it.
///
/// The native backend stores durable session state and nothing else, so a
/// record has to be one: a valid session identifier, UTF-8, decodable under
/// the session size limit, and naming the session it is committed under.
/// The in-memory backend applies the same admission so a guest that passes
/// against it does not fail against the native store.
///
/// # Errors
///
/// Returns [`session_store::SessionError::TooLarge`] past
/// [`MAX_SESSION_BYTES`] and [`session_store::SessionError::InvalidRecord`]
/// for everything else that is not a durable session for `id`.
pub fn admit_session_record(id: &str, value: &[u8]) -> Result<SessionId, session_store::SessionError> {
    admit_durable_session(id, value).map(|admitted| admitted.id)
}

pub(crate) fn admit_scoped_session_record(
    scope: &StoreScope,
    id: &str,
    value: &[u8],
) -> Result<SessionId, session_store::SessionError> {
    let admitted = admit_durable_session(id, value)?;
    if admitted.workspace != *scope.workspace() {
        return Err(session_store::SessionError::InvalidRecord);
    }
    Ok(admitted.id)
}

/// An admitted session record: its id and what the record says about itself.
struct AdmittedSession {
    id: SessionId,
    workspace: WorkspaceRoot,
    /// When the record was last written, as the record itself carries it;
    /// what `session-store.list` reports for the session.
    updated_at: UnixMillis,
}

fn admit_durable_session(id: &str, value: &[u8]) -> Result<AdmittedSession, session_store::SessionError> {
    let id = SessionId::new(id).map_err(|_| session_store::SessionError::InvalidRecord)?;
    if value.len() > MAX_SESSION_BYTES {
        return Err(session_store::SessionError::TooLarge);
    }
    let text = std::str::from_utf8(value).map_err(|_| session_store::SessionError::InvalidRecord)?;
    let state = decode_state(
        &durable_state_text(text),
        DecodeLimits {
            max_value_bytes: MAX_SESSION_BYTES,
            ..DecodeLimits::default()
        },
    )
    .map_err(|_| session_store::SessionError::InvalidRecord)?;
    if state.id != id {
        return Err(session_store::SessionError::InvalidRecord);
    }
    Ok(AdmittedSession {
        id,
        workspace: state.workspace_root,
        updated_at: state.updated_at,
    })
}

/// The durable state a session record carries.
///
/// The embedded core commits its state wrapped in an envelope beside the
/// image bytes its turns attached, as a JSON object whose `state` is the
/// durable state text; any other record is the durable state itself. This
/// is the same reading the guest applies when it loads the record back.
pub fn durable_state_text(text: &str) -> std::borrow::Cow<'_, str> {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Object(mut envelope)) => match envelope.remove("state") {
            Some(serde_json::Value::String(state)) => std::borrow::Cow::Owned(state),
            _ => std::borrow::Cow::Borrowed(text),
        },
        _ => std::borrow::Cow::Borrowed(text),
    }
}

/// A session revision as the guest handed it back: the 32 bytes of a
/// [`ContentHash`], or an invalid record.
///
/// # Errors
///
/// Returns [`session_store::SessionError::InvalidRecord`] for any other length.
pub fn parse_session_revision(bytes: Vec<u8>) -> Result<ContentHash, session_store::SessionError> {
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| session_store::SessionError::InvalidRecord)?;
    Ok(ContentHash::from_bytes(bytes))
}

/// Volatile `session-store`.
///
/// Admits exactly what the native backend admits and revisions records the
/// same way, by content hash, so the two are interchangeable to a guest
/// except that nothing here outlives the process.
#[derive(Default)]
pub struct InMemorySessionBackend {
    state: Mutex<SessionMemory>,
}

#[derive(Default)]
struct SessionMemory {
    sessions: HashMap<WorkspaceStoreScope, HashMap<String, VersionedValue>>,
}

impl InMemorySessionBackend {
    /// Creates an empty session slot.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl SessionBackend for InMemorySessionBackend {
    fn session_load(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<Option<types::VersionedBytes>, session_store::SessionError>> {
        let workspace_scope = scope.workspace_store_scope();
        Box::pin(async move {
            let id = SessionId::new(id).map_err(|_| session_store::SessionError::InvalidRecord)?;
            let state = self
                .state
                .lock()
                .map_err(|_| session_store::SessionError::Unavailable)?;
            Ok(state
                .sessions
                .get(&workspace_scope)
                .and_then(|sessions| sessions.get(id.as_str()))
                .map(|entry| types::VersionedBytes {
                    value: entry.value.clone(),
                    revision: entry.revision.clone(),
                }))
        })
    }

    fn session_commit(
        &self,
        scope: &StoreScope,
        id: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, session_store::SessionError>> {
        let authorized_workspace = scope.workspace().clone();
        let workspace_scope = scope.workspace_store_scope();
        Box::pin(async move {
            let AdmittedSession {
                id,
                workspace,
                updated_at,
            } = admit_durable_session(&id, &value)?;
            if workspace != authorized_workspace {
                return Err(session_store::SessionError::InvalidRecord);
            }
            let expected = expected_revision
                .map(parse_session_revision)
                .transpose()?
                .map(|hash| hash.as_bytes().to_vec());
            let mut state = self
                .state
                .lock()
                .map_err(|_| session_store::SessionError::Unavailable)?;
            let sessions = state.sessions.entry(workspace_scope).or_default();
            if sessions.get(id.as_str()).map(|entry| &entry.revision) != expected.as_ref() {
                return Err(session_store::SessionError::RevisionConflict);
            }
            let revision = ContentHash::of(&value).as_bytes().to_vec();
            sessions.insert(
                id.as_str().to_owned(),
                VersionedValue {
                    value,
                    revision: revision.clone(),
                    updated_at_ms: updated_at.as_millis(),
                },
            );
            Ok(revision)
        })
    }

    fn session_list(
        &self,
        scope: &StoreScope,
    ) -> StorageFuture<'_, Result<Vec<session_store::SessionMetadata>, session_store::SessionError>> {
        let workspace_scope = scope.workspace_store_scope();
        Box::pin(async move {
            let state = self
                .state
                .lock()
                .map_err(|_| session_store::SessionError::Unavailable)?;
            let mut sessions: Vec<_> = state
                .sessions
                .get(&workspace_scope)
                .into_iter()
                .flat_map(|sessions| sessions.iter())
                .map(|(id, value)| session_store::SessionMetadata {
                    id: id.clone(),
                    updated_at_ms: value.updated_at_ms,
                })
                .collect();
            sessions.sort_by(|left, right| {
                right
                    .updated_at_ms
                    .cmp(&left.updated_at_ms)
                    .then_with(|| right.id.cmp(&left.id))
            });
            Ok(sessions)
        })
    }

    fn session_remove(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        let workspace_scope = scope.workspace_store_scope();
        Box::pin(async move {
            let id = SessionId::new(id).map_err(|_| session_store::SessionError::InvalidRecord)?;
            let mut state = self
                .state
                .lock()
                .map_err(|_| session_store::SessionError::Unavailable)?;
            if let Some(sessions) = state.sessions.get_mut(&workspace_scope) {
                sessions.remove(id.as_str());
            }
            Ok(())
        })
    }
}

/// Volatile `oauth-store`.
#[derive(Default)]
pub struct InMemoryOauthBackend {
    state: Mutex<OauthMemory>,
}

#[derive(Default)]
struct OauthMemory {
    oauth: HashMap<StoreAccountScope, HashMap<String, VersionedValue>>,
    next_revision: u64,
}

impl InMemoryOauthBackend {
    /// Creates an empty OAuth slot.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl OauthBackend for InMemoryOauthBackend {
    fn oauth_load(
        &self,
        scope: &StoreScope,
        provider: String,
    ) -> StorageFuture<'_, Result<Option<types::VersionedBytes>, oauth_store::OauthStoreError>> {
        let account = scope.account;
        Box::pin(async move {
            let state = self
                .state
                .lock()
                .map_err(|_| oauth_store::OauthStoreError::Unavailable)?;
            Ok(state
                .oauth
                .get(&account)
                .and_then(|oauth| oauth.get(&provider))
                .map(|entry| types::VersionedBytes {
                    value: entry.value.clone(),
                    revision: entry.revision.clone(),
                }))
        })
    }

    fn oauth_commit(
        &self,
        scope: &StoreScope,
        provider: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, oauth_store::OauthStoreError>> {
        let account = scope.account;
        Box::pin(async move {
            if value.len() > MAX_VALUE_BYTES {
                return Err(oauth_store::OauthStoreError::TooLarge);
            }
            let mut state = self
                .state
                .lock()
                .map_err(|_| oauth_store::OauthStoreError::Unavailable)?;
            if state
                .oauth
                .get(&account)
                .and_then(|oauth| oauth.get(&provider))
                .map(|entry| &entry.revision)
                != expected_revision.as_ref()
            {
                return Err(oauth_store::OauthStoreError::RevisionConflict);
            }
            if state.next_revision == 0 {
                state.next_revision = 1;
            }
            let revision = state.next_revision.to_be_bytes().to_vec();
            state.next_revision += 1;
            state.oauth.entry(account).or_default().insert(
                provider,
                VersionedValue {
                    value,
                    revision: revision.clone(),
                    updated_at_ms: 0,
                },
            );
            Ok(revision)
        })
    }

    fn oauth_remove(
        &self,
        scope: &StoreScope,
        provider: String,
    ) -> StorageFuture<'_, Result<(), oauth_store::OauthStoreError>> {
        let account = scope.account;
        Box::pin(async move {
            let mut state = self
                .state
                .lock()
                .map_err(|_| oauth_store::OauthStoreError::Unavailable)?;
            if let Some(oauth) = state.oauth.get_mut(&account) {
                oauth.remove(&provider);
            }
            Ok(())
        })
    }
}

/// One admitted `config-store` write, reduced to the setting it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigUpdate {
    /// Changes the gateway model that both `core` and `model` project.
    Model(String),
    /// Changes the permission mode projection, `auto`, `ask`, or `full-access`.
    Mode(String),
}

/// Checks a `config-store` write against the record its id names.
///
/// # Errors
///
/// `NotFound` for an id outside [`CONFIG_IDS`], `TooLarge` past the value
/// limit, and `Failed` for a value that is not the record's shape: `model`
/// is a non-empty UTF-8 model id, `core` a JSON object holding only
/// `defaultModel`, and `mode` exactly `auto`, `ask`, or `full-access`.
pub fn admit_config_record(id: &str, value: &[u8]) -> Result<ConfigUpdate, config_store::ConfigError> {
    if !CONFIG_IDS.contains(&id) {
        return Err(config_store::ConfigError::NotFound);
    }
    if value.len() > MAX_VALUE_BYTES {
        return Err(config_store::ConfigError::TooLarge);
    }
    match id {
        "model" => std::str::from_utf8(value)
            .ok()
            .filter(|model| !model.is_empty())
            .map(|model| ConfigUpdate::Model(model.to_owned()))
            .ok_or(config_store::ConfigError::Failed),
        "core" => {
            let document: serde_json::Value =
                serde_json::from_slice(value).map_err(|_| config_store::ConfigError::Failed)?;
            let object = document
                .as_object()
                .filter(|object| object.len() == 1)
                .ok_or(config_store::ConfigError::Failed)?;
            object
                .get("defaultModel")
                .and_then(serde_json::Value::as_str)
                .filter(|model| !model.is_empty())
                .map(|model| ConfigUpdate::Model(model.to_owned()))
                .ok_or(config_store::ConfigError::Failed)
        }
        "mode" => match value {
            b"ask" => Ok(ConfigUpdate::Mode("ask".to_owned())),
            b"auto" => Ok(ConfigUpdate::Mode("auto".to_owned())),
            b"full-access" => Ok(ConfigUpdate::Mode("full-access".to_owned())),
            _ => Err(config_store::ConfigError::Failed),
        },
        _ => Err(config_store::ConfigError::NotFound),
    }
}

/// The component-facing view of settings: the [`CONFIG_IDS`] records, kept
/// consistent with one another.
///
/// This is all a guest ever sees of settings. The native backend fills it
/// from the settings document and writes changes back through the document;
/// the in-memory backend holds nothing else.
#[derive(Debug, Clone, Default)]
pub struct ConfigProjection {
    values: Arc<RwLock<HashMap<&'static str, Vec<u8>>>>,
}

impl ConfigProjection {
    /// A projection holding `model` (with its `core` twin) and `mode`.
    #[must_use]
    pub fn new(model: Option<&str>, mode: &str) -> Self {
        let projection = Self::default();
        if let Some(model) = model {
            projection.apply(&ConfigUpdate::Model(model.to_owned()));
        }
        projection.apply(&ConfigUpdate::Mode(mode.to_owned()));
        projection
    }

    /// The record under `id`, or `None` for an id this store does not hold.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<Vec<u8>> {
        self.values
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    /// Applies an admitted update to every record it touches.
    pub fn apply(&self, update: &ConfigUpdate) {
        let mut values = self.values.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        match update {
            ConfigUpdate::Model(model) => {
                values.insert("model", model.as_bytes().to_vec());
                values.insert("core", core_record(model));
            }
            ConfigUpdate::Mode(mode) => {
                values.insert("mode", mode.as_bytes().to_vec());
            }
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "a JSON object with one string value always serializes"
)]
fn core_record(model: &str) -> Vec<u8> {
    serde_json::to_vec(&object([("defaultModel", serde_json::Value::from(model))]))
        .expect("a model id is JSON encodable")
}

/// Volatile `config-store`: the same records as the native store, held in
/// memory and starting empty.
#[derive(Default)]
pub struct InMemoryConfigBackend {
    projections: Mutex<HashMap<StoreAccountScope, ConfigProjection>>,
}

impl InMemoryConfigBackend {
    /// Creates an empty config slot.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl ConfigBackend for InMemoryConfigBackend {
    fn config_get(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<Option<Vec<u8>>, config_store::ConfigError>> {
        let account = scope.account;
        Box::pin(async move {
            let projections = self
                .projections
                .lock()
                .map_err(|_| config_store::ConfigError::Unavailable)?;
            Ok(projections.get(&account).and_then(|projection| projection.get(&id)))
        })
    }

    fn config_set(
        &self,
        scope: &StoreScope,
        id: String,
        value: Vec<u8>,
    ) -> StorageFuture<'_, Result<(), config_store::ConfigError>> {
        let account = scope.account;
        Box::pin(async move {
            let update = admit_config_record(&id, &value)?;
            self.projections
                .lock()
                .map_err(|_| config_store::ConfigError::Unavailable)?
                .entry(account)
                .or_default()
                .apply(&update);
            Ok(())
        })
    }
}

/// Volatile `prompt-history`.
#[derive(Default)]
pub struct InMemoryHistoryBackend {
    history: Mutex<HashMap<WorkspaceStoreScope, Vec<String>>>,
}

impl InMemoryHistoryBackend {
    /// Creates an empty history slot.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl HistoryBackend for InMemoryHistoryBackend {
    fn history_recent(
        &self,
        scope: &StoreScope,
        workspace_root: String,
        limit: u32,
    ) -> StorageFuture<'_, Result<Vec<String>, prompt_history::HistoryError>> {
        let workspace = scope.workspace().clone();
        let workspace_scope = scope.workspace_store_scope();
        Box::pin(async move {
            if workspace_root != workspace.as_str() {
                return Err(prompt_history::HistoryError::WriteFailed);
            }
            let state = self
                .history
                .lock()
                .map_err(|_| prompt_history::HistoryError::Unavailable)?;
            let values = state.get(&workspace_scope).cloned().unwrap_or_default();
            let limit = usize::try_from(limit)
                .unwrap_or(usize::MAX)
                .min(COMPACTION_RECORD_LIMIT);
            let start = values.len().saturating_sub(limit);
            Ok(values[start..].to_vec())
        })
    }

    fn history_append(
        &self,
        scope: &StoreScope,
        _timestamp_ms: i64,
        workspace_root: String,
        text: Vec<u8>,
    ) -> StorageFuture<'_, Result<prompt_history::AppendOutcome, prompt_history::HistoryError>> {
        let workspace = scope.workspace().clone();
        let workspace_scope = scope.workspace_store_scope();
        Box::pin(async move {
            if workspace_root != workspace.as_str() {
                return Err(prompt_history::HistoryError::WriteFailed);
            }
            if text.len() >= MAX_RECORD_BYTES {
                return Ok(prompt_history::AppendOutcome::RecordTooLarge);
            }
            let text = String::from_utf8(text).map_err(|_| prompt_history::HistoryError::WriteFailed)?;
            let mut state = self
                .history
                .lock()
                .map_err(|_| prompt_history::HistoryError::Unavailable)?;
            let entries = state.entry(workspace_scope).or_default();
            if entries.last() == Some(&text) {
                return Ok(prompt_history::AppendOutcome::Duplicate);
            }
            entries.push(text);
            while entries.len() > COMPACTION_RECORD_LIMIT
                || entries.iter().map(String::len).sum::<usize>() > COMPACTION_BYTE_LIMIT
            {
                entries.remove(0);
            }
            Ok(prompt_history::AppendOutcome::Appended)
        })
    }

    fn history_clear(
        &self,
        scope: &StoreScope,
        workspace_root: String,
    ) -> StorageFuture<'_, Result<(), prompt_history::HistoryError>> {
        let workspace = scope.workspace().clone();
        let workspace_scope = scope.workspace_store_scope();
        Box::pin(async move {
            if workspace_root != workspace.as_str() {
                return Err(prompt_history::HistoryError::WriteFailed);
            }
            self.history
                .lock()
                .map_err(|_| prompt_history::HistoryError::Unavailable)?
                .remove(&workspace_scope);
            Ok(())
        })
    }
}

/// Volatile `result-store`.
#[derive(Default)]
pub struct InMemoryResultBackend {
    state: Mutex<ResultMemory>,
}

#[derive(Default)]
struct ResultMemory {
    results: HashMap<StoreSessionScope, SessionResults>,
}

#[derive(Default)]
struct SessionResults {
    values: HashMap<String, Vec<u8>>,
    next_result: u64,
}

impl InMemoryResultBackend {
    /// Creates an empty result slot.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl ResultBackend for InMemoryResultBackend {
    fn result_put(
        &self,
        scope: &StoreScope,
        value: host_tools::ToolResult,
    ) -> StorageFuture<'_, Result<host_tools::SpillReference, result_store::ResultStoreError>> {
        let session = scope.session;
        Box::pin(async move {
            let mut bytes = Vec::new();
            for item in &value.content {
                match item {
                    host_tools::RichContent::Text(text) | host_tools::RichContent::Json(text) => {
                        bytes.extend_from_slice(text.as_bytes());
                    }
                    host_tools::RichContent::Image(image) => bytes.extend_from_slice(&image.data),
                    host_tools::RichContent::LinkedResource(resource) => {
                        bytes.extend_from_slice(resource.uri.as_bytes());
                    }
                }
            }
            if bytes.len() > MAX_VALUE_BYTES {
                return Err(result_store::ResultStoreError::TooLarge);
            }
            let mut state = self
                .state
                .lock()
                .map_err(|_| result_store::ResultStoreError::Unavailable)?;
            let results = state.results.entry(session).or_default();
            if results.next_result == 0 {
                results.next_result = 1;
            }
            let id = format!("result-{}", results.next_result);
            results.next_result += 1;
            let byte_length = bytes.len() as u64;
            results.values.insert(id.clone(), bytes);
            Ok(host_tools::SpillReference {
                id,
                byte_length,
                media_type: None,
                preview: None,
            })
        })
    }

    fn result_read(
        &self,
        scope: &StoreScope,
        id: String,
        offset: u64,
        max_bytes: u32,
    ) -> StorageFuture<'_, Result<Vec<u8>, result_store::ResultStoreError>> {
        let session = scope.session;
        Box::pin(async move {
            let state = self
                .state
                .lock()
                .map_err(|_| result_store::ResultStoreError::Unavailable)?;
            let stored = state
                .results
                .get(&session)
                .and_then(|results| results.values.get(&id))
                .ok_or(result_store::ResultStoreError::NotFound)?;
            let start = usize::try_from(offset).map_err(|_| result_store::ResultStoreError::InvalidOffset)?;
            if start > stored.len() {
                return Err(result_store::ResultStoreError::InvalidOffset);
            }
            let end = start.saturating_add(max_bytes as usize).min(stored.len());
            Ok(stored[start..end].to_vec())
        })
    }

    fn result_remove(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<(), result_store::ResultStoreError>> {
        let session = scope.session;
        Box::pin(async move {
            let mut state = self
                .state
                .lock()
                .map_err(|_| result_store::ResultStoreError::Unavailable)?;
            if let Some(results) = state.results.get_mut(&session) {
                results.values.remove(&id);
            }
            Ok(())
        })
    }
}

/// A durable session record the store admits, for tests that need one and do
/// not care what is in it beyond the id and when it was last touched.
#[cfg(test)]
pub(crate) fn test_session_record(id: &str, updated_at: i64) -> Vec<u8> {
    let mut state = DurableSessionState::new(
        SessionId::new(id).expect("session id"),
        WorkspaceRoot::new("/workspace").expect("absolute root"),
        UnixMillis::new(0),
        DurableSessionPreferences::new(ModelId::new("rust/test1").expect("model")),
    );
    state.updated_at = UnixMillis::new(updated_at);
    let mut encoded = String::new();
    encode_state(&mut encoded, &state).expect("encode");
    encoded.into_bytes()
}

#[cfg(test)]
mod core_record_tests;
#[cfg(test)]
mod scope_tests;
