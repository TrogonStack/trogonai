//! Production storage adapters for native Preview 3 component hosts.

use crate::core::trogonstack::trogonai::manager_services as manager_wit;
use crate::core::trogonstack::trogonai::relationship_records as wit;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use trogonai_harness_config::{CommitAttempt, ModelPreferencePatch, UserSettingsPatch};
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::{CancelToken, Clock, LeafName, PrivateStore, SecretError, SecretStore, Timer};
use trogonai_harness_session::{
    AppendOutcome, DurableBytes, NativeEmbedSessionStore, NativeEmbedSessionStoreError, PromptHistoryError,
    PromptHistoryStore,
};
use trogonai_harness_types::{ContentHash, Profile, SessionId, UnixMillis};

use crate::core::trogonstack::trogonai::authority_reads::ReadError as AuthorityReadError;
use crate::core::trogonstack::trogonai::authority_reads::{DurableRecord, ReadError};
use crate::core::trogonstack::trogonai::scheduler_transactions::{
    RecordKind as SchedulerRecordKind, TransactionError as SchedulerTransactionError,
};
use crate::core::trogonstack::trogonai::session_writers::{SummaryCursor, SummaryPage};
use crate::core::trogonstack::trogonai::{config_store, prompt_history, session_store, types};
use crate::oauth_storage::trogonstack::trogonai::oauth_store;
use crate::storage::{
    ConfigProjection, ConfigUpdate, StoreScope, admit_config_record, admit_scoped_session_record,
    parse_session_revision,
};
use crate::{ConfigBackend, HistoryBackend, OauthBackend, SessionBackend, StorageFuture};
use session_store::SessionError as SessionStoreError;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::{
    managed::{ManagedChildRequest, ManagedExecutionPersistence, NativeManagedExecutionPersistence},
    runtime::ChildSessionStart,
};
use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName};
use trogonai_harness_subagent::communication::ApprovalStatus;
use trogonai_harness_subagent::communication_store::LoadError as CommunicationStoreLoadError;
use trogonai_harness_subagent::control_store::LoadError as ControlStoreLoadError;
use trogonai_harness_subagent::create_store::LoadError as CreateStoreLoadError;
use trogonai_harness_subagent::operation::OperationIdentitySource;
use trogonai_harness_subagent::queue::QueueStatus;
use trogonai_harness_subagent::relationship_index::IndexError as RelationshipIndexError;
use trogonai_harness_subagent::{communication_store, control_store, create_store};

mod constants;
use constants::{MAX_VALUE_BYTES, OAUTH_LOCK_DEADLINE, OAUTH_LOCK_FILE};

#[path = "native_application.rs"]
mod application;
#[path = "application_receipts.rs"]
mod application_receipts;

impl ConfigProjection {
    /// Projects native settings into the records a guest may see.
    ///
    /// The full settings document never crosses the host boundary.
    #[must_use]
    pub fn from_settings(settings: &trogonai_harness_config::Settings) -> Self {
        let model = settings.active_model();
        let mode = match settings.permission_mode.unwrap_or_default() {
            PermissionMode::Auto => "auto",
            PermissionMode::Ask => "ask",
            PermissionMode::Yolo => "full-access",
        };
        Self::new(model.as_ref().map(|model| model.as_str()), mode)
    }
}

/// Why a narrow native config write could not be persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeConfigWriteError {
    /// The value does not match the component config record.
    Invalid,
    /// Native settings storage is unavailable.
    Unavailable,
    /// Native settings changed too many times to commit safely.
    Conflict,
}

/// Persists only component-owned model and permission-mode projections.
pub trait ConfigWriter: Send + Sync + 'static {
    /// Writes one validated update to the native settings store.
    fn write(&self, update: ConfigUpdate) -> StorageFuture<'_, Result<(), NativeConfigWriteError>>;
}

/// A [`ConfigWriter`] backed by trogonai-harness-config's locked, atomic settings mutations.
pub struct TrogonaiConfigWriter {
    store: Mutex<trogonai_harness_config::Store>,
}

impl TrogonaiConfigWriter {
    /// Wraps an already-open writable native settings store.
    #[must_use]
    pub fn new(store: trogonai_harness_config::Store) -> Self {
        Self {
            store: Mutex::new(store),
        }
    }
}

impl ConfigWriter for TrogonaiConfigWriter {
    fn write(&self, update: ConfigUpdate) -> StorageFuture<'_, Result<(), NativeConfigWriteError>> {
        Box::pin(async move {
            let patch = match &update {
                ConfigUpdate::Model(model) => UserSettingsPatch {
                    model_preference: Some(
                        ModelPreferencePatch::new(trogonai_harness_types::ProviderId::Gateway, model.clone())
                            .map_err(|_| NativeConfigWriteError::Invalid)?,
                    ),
                    ..UserSettingsPatch::default()
                },
                ConfigUpdate::Mode(mode) => UserSettingsPatch {
                    permission_mode: Some(match mode.as_str() {
                        "ask" => PermissionMode::Ask,
                        "auto" => PermissionMode::Auto,
                        "full-access" => PermissionMode::Yolo,
                        _ => return Err(NativeConfigWriteError::Invalid),
                    }),
                    ..UserSettingsPatch::default()
                },
            };
            match self.store.lock().await.attempt_user_patch(patch).await {
                CommitAttempt::Answered(_) => Ok(()),
                CommitAttempt::Failed(failure)
                    if matches!(
                        failure.error,
                        trogonai_harness_config::StoreError::ConcurrentModification
                            | trogonai_harness_config::StoreError::LockBusy
                    ) =>
                {
                    Err(NativeConfigWriteError::Conflict)
                }
                CommitAttempt::Failed(_) => Err(NativeConfigWriteError::Unavailable),
            }
        })
    }
}

/// A secret value and its content-hash compare-and-swap token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionedSecret {
    /// Secret bytes.
    pub value: Vec<u8>,
    /// SHA-256 of the secret bytes.
    pub revision: Vec<u8>,
}

/// Atomic revisioned credential operations shared by native host processes.
pub trait RevisionedSecretStore: Send + Sync + 'static {
    /// Loads a credential and its current content revision.
    fn load(
        &self,
        key: &'static str,
    ) -> StorageFuture<'_, Result<Option<RevisionedSecret>, oauth_store::OauthStoreError>>;

    /// Atomically checks the expected revision and commits a credential.
    fn commit(
        &self,
        key: &'static str,
        value: String,
        expected_revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, oauth_store::OauthStoreError>>;

    /// Removes a credential under the same inter-process lock.
    fn remove(&self, key: &'static str) -> StorageFuture<'_, Result<(), oauth_store::OauthStoreError>>;
}

/// Revisioned adapter preserving [`SecretStore`] semantics under a private-store lock.
pub struct LockedRevisionedSecretStore {
    profile: PrivateStore,
    secrets: Arc<dyn SecretStore>,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    cancel: CancelToken,
}

impl LockedRevisionedSecretStore {
    /// Builds an adapter over the native profile directory and credential store.
    #[must_use]
    pub fn new(
        profile: PrivateStore,
        secrets: Arc<dyn SecretStore>,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
        cancel: CancelToken,
    ) -> Self {
        Self {
            profile,
            secrets,
            clock,
            timer,
            cancel,
        }
    }

    #[expect(clippy::expect_used, reason = "a fixed ASCII file name is always a valid leaf")]
    async fn lock(
        &self,
    ) -> Result<trogonai_harness_host::private_state::PrivateFileLock, oauth_store::OauthStoreError> {
        self.profile
            .lock(
                &LeafName::new(OAUTH_LOCK_FILE).expect("a static lock file is a leaf name"),
                OAUTH_LOCK_DEADLINE,
                self.clock.as_ref(),
                self.timer.as_ref(),
                &self.cancel,
            )
            .await
            .map_err(|_| oauth_store::OauthStoreError::Unavailable)
    }
}

impl RevisionedSecretStore for LockedRevisionedSecretStore {
    fn load(
        &self,
        key: &'static str,
    ) -> StorageFuture<'_, Result<Option<RevisionedSecret>, oauth_store::OauthStoreError>> {
        Box::pin(async move { load_secret(self.secrets.as_ref(), key).await })
    }

    fn commit(
        &self,
        key: &'static str,
        value: String,
        expected_revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, oauth_store::OauthStoreError>> {
        Box::pin(async move {
            let _lock = self.lock().await?;
            commit_secret(self.secrets.as_ref(), key, &value, expected_revision.as_deref()).await
        })
    }

    fn remove(&self, key: &'static str) -> StorageFuture<'_, Result<(), oauth_store::OauthStoreError>> {
        Box::pin(async move {
            let _lock = self.lock().await?;
            self.secrets.delete(key).await.map_err(map_secret_write_error)
        })
    }
}

/// Native `oauth-store` over the profile secret store.
pub struct NativeOauthBackend {
    secrets: Arc<dyn RevisionedSecretStore>,
}

impl NativeOauthBackend {
    /// Adapts a revisioned secret store to the component OAuth slot.
    #[must_use]
    pub const fn new(secrets: Arc<dyn RevisionedSecretStore>) -> Self {
        Self { secrets }
    }
}

/// Native `session-store` over workspace session files.
pub struct NativeSessionBackend {
    sessions: NativeEmbedSessionStore,
    account: std::sync::OnceLock<u64>,
}

impl NativeSessionBackend {
    /// Adapts the native durable session codec to the component store slot.
    #[must_use]
    pub const fn new(sessions: NativeEmbedSessionStore) -> Self {
        Self {
            sessions,
            account: std::sync::OnceLock::new(),
        }
    }
}

impl SessionBackend for NativeSessionBackend {
    fn application_resume(
        &self,
        scope: StoreScope,
        root: SessionId,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        Box::pin(async move {
            self.authority_root(&scope, root.clone())
                .await
                .map_err(|_| session_store::SessionError::NotFound)?;
            application_receipts::restore(self, &scope, &root).await
        })
    }
    fn application_approvals(
        &self,
        scope: StoreScope,
    ) -> StorageFuture<'_, Result<Vec<trogonai_harness_subagent::communication::Approval>, session_store::SessionError>>
    {
        Box::pin(self.application_offers(scope))
    }
    fn application_answer(
        &self,
        scope: StoreScope,
        approval: trogonai_harness_subagent::communication::Approval,
        answer: trogonai_harness_permissions::PromptAnswer,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        Box::pin(self.application_commit_answer(scope, approval, answer))
    }
    fn application_permission(
        &self,
        scope: StoreScope,
        id: SessionId,
        event: trogonai_harness_permissions::session_state::ConfirmedRuleEvent,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        Box::pin(self.application_confirm_permission(scope, id, event))
    }
    fn requires_root_admission(&self) -> bool {
        true
    }

    fn ordinary_list(
        &self,
        scope: StoreScope,
        parent: String,
        cursor: Option<crate::core::trogonstack::trogonai::session_writers::SummaryCursor>,
        limit: u32,
    ) -> StorageFuture<
        '_,
        Result<crate::core::trogonstack::trogonai::session_writers::SummaryPage, session_store::SessionError>,
    > {
        Box::pin(async move {
            if !(1..=32).contains(&limit) {
                return Err(SessionStoreError::TooLarge);
            }
            let parent = SessionId::new(parent).map_err(|_| SessionStoreError::NotFound)?;
            let root = self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| SessionStoreError::NotFound)?;
            let continuation = cursor
                .map(|c| {
                    Ok::<_, SessionStoreError>(trogonai_harness_session::store_types::ResumableSessionContinuation {
                        updated_at_ms: trogonai_harness_types::UnixMillis::new(c.updated_at_ms),
                        id: SessionId::new(c.id).map_err(|_| SessionStoreError::InvalidRecord)?,
                    })
                })
                .transpose()?;
            let page = trogonai_harness_session::listing::list_workspace_page(
                self.sessions.session_store(),
                continuation,
                limit as usize,
                &self.sessions.host(),
            )
            .await
            .map_err(|_| SessionStoreError::InvalidRecord)?;
            if page.skipped_invalid != 0 {
                return Err(SessionStoreError::InvalidRecord);
            }
            let mut admitted = Vec::new();
            let mut next = None;
            for (index, summary) in page.summaries.iter().enumerate() {
                let belongs = match self.authority_root(&scope, summary.id.clone()).await {
                    Ok(found) => found == root,
                    Err(crate::core::trogonstack::trogonai::authority_reads::ReadError::Unauthorized) => false,
                    Err(crate::core::trogonstack::trogonai::authority_reads::ReadError::Unavailable) => {
                        return Err(SessionStoreError::Unavailable);
                    }
                    Err(_) => return Err(SessionStoreError::InvalidRecord),
                };
                if belongs {
                    admitted.push(summary.clone());
                    if serde_json::to_vec(&admitted)
                        .map_err(|_| SessionStoreError::InvalidRecord)?
                        .len()
                        > 256 * 1024
                    {
                        admitted.pop();
                        if index == 0 {
                            return Err(SessionStoreError::TooLarge);
                        }
                        let previous = &page.summaries[index - 1];
                        next = Some(SummaryCursor {
                            updated_at_ms: previous.updated_at_ms.as_millis(),
                            id: previous.id.as_str().to_owned(),
                        });
                        break;
                    }
                }
                if page.has_more || index + 1 < page.summaries.len() {
                    next = Some(SummaryCursor {
                        updated_at_ms: summary.updated_at_ms.as_millis(),
                        id: summary.id.as_str().to_owned(),
                    });
                } else {
                    next = None;
                }
            }
            Ok(SummaryPage {
                records: serde_json::to_vec(&admitted).map_err(|_| SessionStoreError::InvalidRecord)?,
                next,
            })
        })
    }
    fn ensure_managed(
        &self,
        scope: StoreScope,
        parent: String,
        request: Vec<u8>,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        Box::pin(async move {
            if request.len() > 512 * 1024 {
                return Err(SessionStoreError::TooLarge);
            }
            let mut request: ManagedChildRequest =
                serde_json::from_slice(&request).map_err(|_| SessionStoreError::InvalidRecord)?;
            if request.parent.as_str() != parent {
                return Err(SessionStoreError::NotFound);
            }
            self.authority_root(&scope, request.parent.clone())
                .await
                .map_err(|_| SessionStoreError::NotFound)?;
            scope
                .authority
                .application(|app| app.validate_startup(&mut request))
                .map_err(|_| SessionStoreError::NotFound)?;
            let admitted = scope
                .authority
                .managed(&request.child)
                .ok_or(SessionStoreError::NotFound)?;
            let admitted_work = admitted.active.as_ref().ok_or(SessionStoreError::NotFound)?;
            if admitted_work.id != request.work
                || admitted_work.permission_mode != request.permission_mode
                || admitted_work.request_fingerprint
                    != trogonai_harness_subagent::model_contract::request_fingerprint(&request.request)
            {
                return Err(SessionStoreError::NotFound);
            }
            let sessions = self.sessions.clone();
            tokio::task::spawn_blocking(move || {
                futures_executor::block_on(async move {
                    let host = sessions.host();
                    let mut capability = sessions
                        .session_store()
                        .open_subagent_control_writable(&request.parent)
                        .await
                        .map_err(|_| SessionStoreError::NotFound)?;
                    // The caller retains the registry lock across admission and startup.
                    let registry =
                        trogonai_harness_subagent::child_state::Store::new(&mut capability, request.parent.clone())
                            .load()
                            .await
                            .map_err(|_| SessionStoreError::InvalidRecord)?;
                    let reserved = registry
                        .children
                        .iter()
                        .find(|child| child.id == request.child)
                        .and_then(|child| child.active.as_ref())
                        .ok_or(SessionStoreError::NotFound)?;
                    if reserved.id != request.work
                        || reserved.request_fingerprint
                            != trogonai_harness_subagent::model_contract::request_fingerprint(&request.request)
                        || reserved.permission_mode != request.permission_mode
                    {
                        return Err(SessionStoreError::NotFound);
                    }
                    let start = ChildSessionStart {
                        options: Default::default(),
                        wait: sessions.wait(),
                    };
                    NativeManagedExecutionPersistence::new(sessions.session_store(), &start)
                        .ensure_child(&host, request.input())
                        .await
                        .map_err(|_| SessionStoreError::Unavailable)
                })
            })
            .await
            .map_err(|_| SessionStoreError::Unavailable)?
        })
    }
    fn child_start(
        &self,
        scope: StoreScope,
        parent: String,
        id: String,
        model: Option<String>,
        effort: Option<String>,
    ) -> StorageFuture<'_, Result<Option<Box<dyn crate::session_writers::StartupBackend>>, session_store::SessionError>>
    {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| session_store::SessionError::NotFound)?;
            let id = SessionId::new(id).map_err(|_| session_store::SessionError::InvalidRecord)?;
            let root = self
                .authority_root(&scope, parent.clone())
                .await
                .map_err(|_| session_store::SessionError::NotFound)?;
            let sessions = self.sessions.clone();
            tokio::task::spawn_blocking(move || {
                futures_executor::block_on(async move {
                    let host = sessions.host();
                    let mut cap = sessions
                        .session_store()
                        .open_subagent_control_writable(&root)
                        .await
                        .map_err(|_| session_store::SessionError::NotFound)?;
                    let mut reservations = trogonai_harness_subagent::create_store::Store::new(&mut cap, root);
                    let _lock = reservations
                        .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
                        .await
                        .map_err(|_| session_store::SessionError::Unavailable)?;
                    let record = reservations
                        .load_optional()
                        .await
                        .map_err(|_| session_store::SessionError::InvalidRecord)?
                        .ok_or(session_store::SessionError::NotFound)?;
                    let Some(admission) = scope.authority.child(&id) else {
                        let stored = sessions
                            .load_encoded(&id)
                            .await
                            .map_err(map_session_error)?
                            .ok_or(session_store::SessionError::NotFound)?;
                        admit_scoped_session_record(&scope, id.as_str(), &stored.value)?;
                        let mut child_capability = sessions
                            .session_store()
                            .open_subagent_control_read_only(&id)
                            .await
                            .map_err(|_| session_store::SessionError::NotFound)?;
                        let control =
                            trogonai_harness_subagent::control_store::Store::new(&mut child_capability, id.clone())
                                .load_optional()
                                .await
                                .map_err(|_| session_store::SessionError::InvalidRecord)?
                                .ok_or(session_store::SessionError::NotFound)?;
                        let effort = effort
                            .as_ref()
                            .map(|value| serde_json::from_str::<trogonai_harness_types::config::ReasoningEffort>(value))
                            .transpose()
                            .map_err(|_| session_store::SessionError::InvalidRecord)?;
                        if control.parent_id.as_ref() != Some(&parent)
                            || !record.entries.iter().any(|entry| entry.child_id == id)
                            || model.as_deref() != control.configuration.model.as_ref().map(|model| model.as_str())
                            || effort != control.configuration.effort
                        {
                            return Err(session_store::SessionError::NotFound);
                        }
                        return Ok(None);
                    };
                    if admission.parent != parent
                        || !record.entries.contains(&admission.entry)
                        || model.as_deref() != admission.configuration.model.as_ref().map(|m| m.as_str())
                        || effort
                            .as_ref()
                            .map(|e| serde_json::from_str::<trogonai_harness_types::config::ReasoningEffort>(e))
                            .transpose()
                            .map_err(|_| session_store::SessionError::InvalidRecord)?
                            != admission.configuration.effort
                    {
                        return Err(session_store::SessionError::NotFound);
                    }
                    let stored = sessions
                        .load_encoded(&parent)
                        .await
                        .map_err(map_session_error)?
                        .ok_or(session_store::SessionError::NotFound)?;
                    let parent_state = trogonai_harness_session::durable_state_codec::decode_state(
                        std::str::from_utf8(&stored.value).map_err(|_| session_store::SessionError::InvalidRecord)?,
                        Default::default(),
                    )
                    .map_err(|_| session_store::SessionError::InvalidRecord)?;
                    let mut preferences = parent_state.preferences;
                    if let Some(model) = model {
                        preferences.model = trogonai_harness_types::ModelId::new(model)
                            .map_err(|_| session_store::SessionError::InvalidRecord)?;
                    }
                    if let Some(effort) = effort {
                        preferences.effort =
                            serde_json::from_str(&effort).map_err(|_| session_store::SessionError::InvalidRecord)?;
                    }
                    let now = host
                        .clock
                        .now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_err(|_| session_store::SessionError::Unavailable)?
                        .as_millis();
                    let mut state = trogonai_harness_session::durable_state::DurableSessionState::new(
                        id,
                        sessions.session_store().workspace_root().clone(),
                        trogonai_harness_types::UnixMillis::new(
                            i64::try_from(now).map_err(|_| session_store::SessionError::Unavailable)?,
                        ),
                        preferences,
                    );
                    state.conversation_language = parent_state.conversation_language;
                    match sessions.start_component_child(state).await {
                        Ok(writable) => Ok(Some(Box::new(ComponentStartup { sessions, writable })
                            as Box<dyn crate::session_writers::StartupBackend>)),
                        Err(trogonai_harness_session::start::StartError::Start(
                            trogonai_harness_session::writable::SessionStartError::AlreadyExists,
                        )) => Ok(None),
                        Err(
                            trogonai_harness_session::start::StartError::Start(
                                trogonai_harness_session::writable::SessionStartError::Indeterminate,
                            )
                            | trogonai_harness_session::start::StartError::Children(_),
                        ) => Err(session_store::SessionError::Failed),
                        Err(_) => Err(session_store::SessionError::Unavailable),
                    }
                })
            })
            .await
            .map_err(|_| session_store::SessionError::Unavailable)?
        })
    }

    fn writer_open(
        &self,
        scope: StoreScope,
        parent: String,
        id: String,
    ) -> StorageFuture<'_, Result<Box<dyn crate::WriterBackend>, session_store::SessionError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| session_store::SessionError::NotFound)?;
            let id = SessionId::new(id).map_err(|_| session_store::SessionError::NotFound)?;
            let root = self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| session_store::SessionError::NotFound)?;
            if self
                .authority_root(&scope, id.clone())
                .await
                .map_err(|_| session_store::SessionError::NotFound)?
                != root
            {
                return Err(session_store::SessionError::NotFound);
            }
            let sessions = self.sessions.clone();
            let writer =
                tokio::task::spawn_blocking(move || futures_executor::block_on(sessions.open_component_writer(&id)))
                    .await
                    .map_err(|_| session_store::SessionError::Unavailable)?
                    .map_err(map_session_error)?;
            Ok(Box::new(ComponentWriter {
                writer,
                scope,
                stopped: false,
            }) as Box<dyn crate::WriterBackend>)
        })
    }

    fn manager_bootstrap(
        &self,
        scope: StoreScope,
        parent: String,
        id: String,
    ) -> StorageFuture<'_, Result<manager_wit::BootstrapMetadata, manager_wit::BootstrapError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| manager_wit::BootstrapError::OpenNotFound)?;
            let root = self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| manager_wit::BootstrapError::OpenNotFound)?;
            let id = SessionId::new(id).map_err(|_| manager_wit::BootstrapError::OpenNotFound)?;
            if self
                .authority_root(&scope, id.clone())
                .await
                .map_err(|_| manager_wit::BootstrapError::OpenNotFound)?
                != root
            {
                return Err(manager_wit::BootstrapError::OpenNotFound);
            }
            let sessions = self.sessions.session_store();
            let v = sessions
                .load_subagent_bootstrap_metadata(&id)
                .await
                .map_err(crate::manager_errors::bootstrap_error)?;
            Ok(manager_wit::BootstrapMetadata {
                name: v.name,
                model: v.preferences.model.as_str().to_owned(),
                effort: serde_json::to_string(&v.preferences.effort)
                    .map_err(|_| manager_wit::BootstrapError::NotThisSession)?,
                fast_mode: v.preferences.fast_mode,
                service_tier: v.preferences.service_tier.enabled(),
            })
        })
    }
    fn manager_invalidate(
        &self,
        scope: StoreScope,
        parent: String,
    ) -> StorageFuture<'_, Result<(), manager_wit::InvalidateError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| manager_wit::InvalidateError::UnavailableNotFound)?;
            let root = self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| manager_wit::InvalidateError::UnavailableNotFound)?;
            let _ = root;
            let sessions = self.sessions.session_store();
            trogonai_harness_session::listing::invalidate_index(sessions, &self.sessions.host())
                .await
                .map_err(crate::manager_errors::invalidate_error)
        })
    }
    fn manager_history(
        &self,
        scope: StoreScope,
        parent: String,
        id: String,
        cursor: Option<String>,
        limit: u32,
    ) -> StorageFuture<'_, Result<manager_wit::HistoryPage, manager_wit::HistoryError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| manager_wit::HistoryError::SessionStoreUnavailable)?;
            let root = self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| manager_wit::HistoryError::SessionStoreUnavailable)?;
            let id = SessionId::new(id).map_err(|_| manager_wit::HistoryError::SessionStoreUnavailable)?;
            if self
                .authority_root(&scope, id.clone())
                .await
                .map_err(|_| manager_wit::HistoryError::SessionStoreUnavailable)?
                != root
            {
                return Err(manager_wit::HistoryError::SessionStoreUnavailable);
            }
            let sessions = self.sessions.session_store();
            if cursor.as_ref().is_some_and(|c| c.len() > 1024) {
                return Err(manager_wit::HistoryError::InvalidHistoryPageCursor);
            }
            let v = trogonai_harness_session::load_history_page(
                sessions,
                &id,
                cursor.as_deref(),
                limit as usize,
                &self.sessions.host(),
            )
            .await
            .map_err(crate::manager_errors::history_error)?;
            let turns = serde_json::to_vec(&v.turns).map_err(|_| manager_wit::HistoryError::CorruptSession)?;
            if turns.len() > 16 * 1024 * 1024 {
                return Err(manager_wit::HistoryError::CorruptSession);
            }
            Ok(manager_wit::HistoryPage {
                session_id: v.session_id.as_str().to_owned(),
                revision_ms: v.revision_ms.as_millis(),
                history_len: v.history_len as u32,
                turns,
                next_cursor: v.next_cursor,
            })
        })
    }

    fn relationship_ensure_child(
        &self,
        scope: StoreScope,
        parent: String,
        target: String,
        child_id: String,
    ) -> StorageFuture<'_, Result<wit::EnsureResult, wit::IndexError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| wit::IndexError::SessionNotFound)?;
            let target = SessionId::new(target).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, target.clone())
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let child_id =
                trogonai_harness_types::SubagentId::new(child_id).map_err(|_| wit::IndexError::SessionNotFound)?;
            let child_session = SessionId::new(child_id.as_str()).map_err(|_| wit::IndexError::SessionNotFound)?;
            let root = self
                .authority_root(&scope, target.clone())
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            if self.authority_root(&scope, child_session.clone()).await.ok().as_ref() != Some(&root) {
                self.validate_initial_child(&scope, &root, &child_session)
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?;
                if scope.authority.child(&child_session).as_ref().map(|a| &a.parent) != Some(&target) {
                    return Err(wit::IndexError::SessionNotFound);
                }
            }
            let index = trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
                self.sessions.session_store(),
                &target,
            );
            let value = index
                .ensure_child(&child_id, &self.sessions.host())
                .await
                .map_err(relationship_error)?;
            Ok(wit::EnsureResult {
                slot: value.slot,
                generation: value.generation,
                changed: value.changed,
            })
        })
    }
    fn relationship_remove_child(
        &self,
        scope: StoreScope,
        parent: String,
        target: String,
        child_id: String,
    ) -> StorageFuture<'_, Result<bool, wit::IndexError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| wit::IndexError::SessionNotFound)?;
            let target = SessionId::new(target).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, target.clone())
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let child_id =
                trogonai_harness_types::SubagentId::new(child_id).map_err(|_| wit::IndexError::SessionNotFound)?;
            let child_session = SessionId::new(child_id.as_str()).map_err(|_| wit::IndexError::SessionNotFound)?;
            let root = self
                .authority_root(&scope, target.clone())
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?;
            if self.authority_root(&scope, child_session.clone()).await.ok().as_ref() != Some(&root) {
                self.validate_initial_child(&scope, &root, &child_session)
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?;
                if scope.authority.child(&child_session).as_ref().map(|a| &a.parent) != Some(&target) {
                    return Err(wit::IndexError::SessionNotFound);
                }
            }
            let index = trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
                self.sessions.session_store(),
                &target,
            );
            let value = index
                .remove_child(&child_id, &self.sessions.host())
                .await
                .map_err(relationship_error)?;
            Ok(value)
        })
    }
    fn relationship_bump_generation(
        &self,
        scope: StoreScope,
        parent: String,
        target: String,
    ) -> StorageFuture<'_, Result<u64, wit::IndexError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| wit::IndexError::SessionNotFound)?;
            let target = SessionId::new(target).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, target.clone())
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let index = trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
                self.sessions.session_store(),
                &target,
            );
            let value = index
                .bump_generation(&self.sessions.host())
                .await
                .map_err(relationship_error)?;
            Ok(value)
        })
    }
    fn relationship_recover_for_query(
        &self,
        scope: StoreScope,
        parent: String,
        target: String,
    ) -> StorageFuture<'_, Result<(), wit::IndexError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| wit::IndexError::SessionNotFound)?;
            let target = SessionId::new(target).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, target.clone())
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let index = trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
                self.sessions.session_store(),
                &target,
            );
            index
                .recover_for_query(&self.sessions.host())
                .await
                .map_err(relationship_error)?;
            Ok(())
        })
    }
    fn relationship_repair_for_query(
        &self,
        scope: StoreScope,
        parent: String,
        target: String,
    ) -> StorageFuture<'_, Result<(), wit::IndexError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| wit::IndexError::SessionNotFound)?;
            let target = SessionId::new(target).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, target.clone())
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let index = trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
                self.sessions.session_store(),
                &target,
            );
            index
                .repair_for_query(&self.sessions.host())
                .await
                .map_err(relationship_error)?;
            Ok(())
        })
    }
    fn relationship_page(
        &self,
        scope: StoreScope,
        parent: String,
        target: String,
        cursor: Option<wit::Cursor>,
        limit: u32,
        scan: u32,
    ) -> StorageFuture<'_, Result<wit::CandidatePage, wit::IndexError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| wit::IndexError::SessionNotFound)?;
            let target = SessionId::new(target).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, target.clone())
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let cursor = cursor.map(|c| trogonai_harness_subagent::relationship_index::Cursor {
                generation: c.generation,
                offset: c.offset,
            });
            let limit = trogonai_harness_subagent::paging::PageLimit::new(limit as usize)
                .map_err(|_| wit::IndexError::InvalidCursor)?;
            let scan = trogonai_harness_subagent::relationship_index::ScanLimit::new(scan as usize)
                .map_err(|_| wit::IndexError::InvalidCursor)?;
            let index = trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
                self.sessions.session_store(),
                &target,
            );
            let value = index.page(cursor, limit, scan).await.map_err(relationship_error)?;
            Ok(wit::CandidatePage {
                generation: value.generation,
                start_offset: value.start_offset,
                next_offset: value.next_offset,
                high_watermark: value.high_watermark,
                candidates: value
                    .candidates
                    .into_iter()
                    .map(|c| wit::Candidate {
                        child_id: c.child_id.as_str().to_owned(),
                        slot: c.slot,
                    })
                    .collect(),
                slots_read: value.slots_read as u32,
                has_more: value.has_more,
            })
        })
    }
    fn relationship_state(
        &self,
        scope: StoreScope,
        parent: String,
        target: String,
    ) -> StorageFuture<'_, Result<wit::IndexState, wit::IndexError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| wit::IndexError::SessionNotFound)?;
            let target = SessionId::new(target).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, target.clone())
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let index = trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
                self.sessions.session_store(),
                &target,
            );
            let value = index.state().await.map_err(relationship_error)?;
            Ok(wit::IndexState {
                generation: value.generation,
                high_watermark: value.high_watermark,
            })
        })
    }
    fn relationship_candidate_at(
        &self,
        scope: StoreScope,
        parent: String,
        target: String,
        expected_generation: u64,
        slot_index: u64,
    ) -> StorageFuture<'_, Result<Option<wit::Candidate>, wit::IndexError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| wit::IndexError::SessionNotFound)?;
            let target = SessionId::new(target).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, target.clone())
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let index = trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
                self.sessions.session_store(),
                &target,
            );
            let value = index
                .candidate_at(expected_generation, slot_index)
                .await
                .map_err(relationship_error)?;
            Ok(value.map(|v| wit::Candidate {
                child_id: v.child_id.as_str().to_owned(),
                slot: v.slot,
            }))
        })
    }
    fn relationship_lookup_slot(
        &self,
        scope: StoreScope,
        parent: String,
        target: String,
        child_id: String,
    ) -> StorageFuture<'_, Result<Option<wit::LookupResult>, wit::IndexError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| wit::IndexError::SessionNotFound)?;
            let target = SessionId::new(target).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, target.clone())
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let child_id =
                trogonai_harness_types::SubagentId::new(child_id).map_err(|_| wit::IndexError::SessionNotFound)?;
            let child_session = SessionId::new(child_id.as_str()).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, target.clone())
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, child_session)
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let index = trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
                self.sessions.session_store(),
                &target,
            );
            let value = index.lookup_slot(&child_id).await.map_err(relationship_error)?;
            Ok(value.map(|v| wit::LookupResult {
                generation: v.generation,
                slot: v.slot,
            }))
        })
    }
    fn relationship_migrate_legacy_page(
        &self,
        scope: StoreScope,
        parent: String,
        target: String,
    ) -> StorageFuture<'_, Result<wit::MigrationStats, wit::IndexError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| wit::IndexError::SessionNotFound)?;
            let target = SessionId::new(target).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, target.clone())
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let index = trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
                self.sessions.session_store(),
                &target,
            );
            let value = index
                .migrate_legacy_page(&self.sessions.host())
                .await
                .map_err(relationship_error)?;
            Ok(wit::MigrationStats {
                candidate_reads: value.candidate_reads as u32,
                indexed_edges: value.indexed_edges as u32,
            })
        })
    }
    fn relationship_delivery_page(
        &self,
        scope: StoreScope,
        parent: String,
        target: String,
        limit: u32,
        scan: u32,
    ) -> StorageFuture<'_, Result<wit::CandidatePage, wit::IndexError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| wit::IndexError::SessionNotFound)?;
            let target = SessionId::new(target).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, target.clone())
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let limit = trogonai_harness_subagent::paging::PageLimit::new(limit as usize)
                .map_err(|_| wit::IndexError::InvalidCursor)?;
            let scan = trogonai_harness_subagent::relationship_index::ScanLimit::new(scan as usize)
                .map_err(|_| wit::IndexError::InvalidCursor)?;
            let index = trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
                self.sessions.session_store(),
                &target,
            );
            let value = index.delivery_page(limit, scan).await.map_err(relationship_error)?;
            Ok(wit::CandidatePage {
                generation: value.generation,
                start_offset: value.start_offset,
                next_offset: value.next_offset,
                high_watermark: value.high_watermark,
                candidates: value
                    .candidates
                    .into_iter()
                    .map(|c| wit::Candidate {
                        child_id: c.child_id.as_str().to_owned(),
                        slot: c.slot,
                    })
                    .collect(),
                slots_read: value.slots_read as u32,
                has_more: value.has_more,
            })
        })
    }
    fn relationship_advance_delivery(
        &self,
        scope: StoreScope,
        parent: String,
        target: String,
        expected_start: u64,
        next_offset: u64,
    ) -> StorageFuture<'_, Result<(), wit::IndexError>> {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| wit::IndexError::SessionNotFound)?;
            let target = SessionId::new(target).map_err(|_| wit::IndexError::SessionNotFound)?;
            if self
                .authority_root(&scope, parent)
                .await
                .map_err(|_| wit::IndexError::SessionNotFound)?
                != self
                    .authority_root(&scope, target.clone())
                    .await
                    .map_err(|_| wit::IndexError::SessionNotFound)?
            {
                return Err(wit::IndexError::SessionNotFound);
            }
            let index = trogonai_harness_subagent::relationship_index::RelationshipIndex::new(
                self.sessions.session_store(),
                &target,
            );
            index
                .advance_delivery(expected_start, next_offset, &self.sessions.host())
                .await
                .map_err(relationship_error)?;
            Ok(())
        })
    }

    fn transaction_open(
        &self,
        scope: StoreScope,
        parent: String,
        id: String,
        writable: bool,
    ) -> StorageFuture<
        '_,
        Result<
            Box<dyn crate::scheduler_transactions::TransactionBackend>,
            crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError,
        >,
    > {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| SchedulerTransactionError::Unauthorized)?;
            let id = SessionId::new(id).map_err(|_| SchedulerTransactionError::Unauthorized)?;
            let root = self
                .authority_root(&scope, parent)
                .await
                .map_err(transaction_read_error)?;
            if self.authority_root(&scope, id.clone()).await.ok().as_ref() != Some(&root) {
                self.validate_initial_child(&scope, &root, &id).await?;
            }
            let sessions = self.sessions.session_store();
            let mut capability = if writable {
                sessions.open_subagent_control_writable(&id).await
            } else {
                sessions.open_subagent_control_read_only(&id).await
            }
            .map_err(|_| SchedulerTransactionError::Unavailable)?;
            let lock = if writable {
                let host = self.sessions.host();
                Some(
                    trogonai_harness_subagent::control_store::Store::new(&mut capability, id.clone())
                        .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
                        .await
                        .map_err(|e| match e {
                            trogonai_harness_subagent::control_store::LockError::Busy => {
                                SchedulerTransactionError::Busy
                            }
                            trogonai_harness_subagent::control_store::LockError::Unsupported => {
                                SchedulerTransactionError::Unsupported
                            }
                            trogonai_harness_subagent::control_store::LockError::Child(e) => transaction_child_error(e),
                        })?,
                )
            } else {
                None
            };
            Ok(Box::new(NativeRecordTransaction {
                sessions: self.sessions.clone(),
                reservation: id == root,
                authority: scope.authority.clone(),
                scope_locks: Default::default(),
                observed: Default::default(),
                _lock: lock,
                capability,
                id,
                writable,
            })
                as Box<dyn crate::scheduler_transactions::TransactionBackend>)
        })
    }
    fn transaction_scope(
        &self,
        scope: StoreScope,
        parent: String,
        id: String,
        writable: bool,
    ) -> StorageFuture<
        '_,
        Result<
            Box<dyn crate::scheduler_transactions::TransactionBackend>,
            crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError,
        >,
    > {
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| SchedulerTransactionError::Unauthorized)?;
            let id = SessionId::new(id).map_err(|_| SchedulerTransactionError::Unauthorized)?;
            let root = self
                .authority_root(&scope, parent)
                .await
                .map_err(transaction_read_error)?;
            if self.authority_root(&scope, id.clone()).await.ok().as_ref() != Some(&root) {
                self.validate_initial_child(&scope, &root, &id).await?;
            }
            let sessions = self.sessions.session_store();
            let capability = if writable {
                sessions.open_subagent_control_writable(&id).await
            } else {
                sessions.open_subagent_control_read_only(&id).await
            }
            .map_err(|_| SchedulerTransactionError::Unavailable)?;
            let lock = None;
            Ok(Box::new(NativeRecordTransaction {
                sessions: self.sessions.clone(),
                reservation: id == root,
                authority: scope.authority.clone(),
                scope_locks: Default::default(),
                observed: Default::default(),
                _lock: lock,
                capability,
                id,
                writable,
            })
                as Box<dyn crate::scheduler_transactions::TransactionBackend>)
        })
    }
    fn authority_open(
        &self,
        scope: &crate::StoreScope,
        parent: String,
    ) -> StorageFuture<'_, Result<String, crate::core::trogonstack::trogonai::authority_reads::ReadError>> {
        let scope = scope.clone();
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| ReadError::Unauthorized)?;
            Ok(self.authority_root(&scope, parent).await?.as_str().to_owned())
        })
    }
    fn authority_read(
        &self,
        scope: &crate::StoreScope,
        parent: String,
        root: String,
        id: String,
        control: bool,
    ) -> StorageFuture<'_, Result<Option<Vec<u8>>, crate::core::trogonstack::trogonai::authority_reads::ReadError>>
    {
        let scope = scope.clone();
        Box::pin(async move {
            let parent = SessionId::new(parent).map_err(|_| ReadError::Unauthorized)?;
            let id = SessionId::new(id).map_err(|_| ReadError::Unauthorized)?;
            if self.authority_root(&scope, parent).await?.as_str() != root
                || self.authority_root(&scope, id.clone()).await?.as_str() != root
            {
                return Err(ReadError::Unauthorized);
            }
            self.authority_bytes(&id, control).await
        })
    }

    fn session_load(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<Option<types::VersionedBytes>, session_store::SessionError>> {
        let scope = scope.clone();
        Box::pin(async move {
            let id = SessionId::new(id).map_err(|_| session_store::SessionError::InvalidRecord)?;
            if scope.authority.root().is_some() {
                self.authority_root(&scope, id.clone())
                    .await
                    .map_err(|_| session_store::SessionError::NotFound)?;
            }
            self.sessions
                .load_component(&id)
                .await
                .map_err(map_session_error)
                .and_then(|stored| {
                    stored
                        .map(|stored| {
                            admit_scoped_session_record(&scope, id.as_str(), &stored.value)?;
                            Ok(types::VersionedBytes {
                                value: stored.value,
                                revision: stored.revision.as_bytes().to_vec(),
                            })
                        })
                        .transpose()
                })
        })
    }

    fn session_commit(
        &self,
        scope: &StoreScope,
        id: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, session_store::SessionError>> {
        let sessions = self.sessions.clone();
        let scope = scope.clone();
        Box::pin(async move {
            admit_scoped_session_record(&scope, &id, &value)?;
            let session_id = SessionId::new(&id).map_err(|_| session_store::SessionError::InvalidRecord)?;
            if scope.authority.root().is_some() {
                self.authority_root(&scope, session_id.clone())
                    .await
                    .map_err(|_| session_store::SessionError::NotFound)?;
            }
            let current = sessions.load_component(&session_id).await.map_err(map_session_error)?;
            validate_permission_transition(
                &scope,
                &session_id,
                current.as_ref().map(|current| current.value.as_slice()),
                &value,
            )?;
            let expected = expected_revision.map(parse_session_revision).transpose()?;
            tokio::task::spawn_blocking(move || {
                futures_executor::block_on(sessions.commit_component(&value, expected.as_ref()))
            })
            .await
            .map_err(|_| session_store::SessionError::Unavailable)?
            .map(|revision| revision.as_bytes().to_vec())
            .map_err(map_session_error)
        })
    }

    fn session_list(
        &self,
        scope: &StoreScope,
    ) -> StorageFuture<'_, Result<Vec<session_store::SessionMetadata>, session_store::SessionError>> {
        let scope = scope.clone();
        Box::pin(async move {
            let sessions = self.sessions.list().await.map_err(map_session_error)?;
            let mut admitted = Vec::new();
            for session in sessions {
                if session.workspace_root.as_ref() != Some(scope.workspace()) {
                    continue;
                }
                if scope.authority.root().is_some() && self.authority_root(&scope, session.id.clone()).await.is_err() {
                    continue;
                }
                admitted.push(session_store::SessionMetadata {
                    id: session.id.as_str().to_owned(),
                    updated_at_ms: session.updated_at.as_millis(),
                });
            }
            Ok(admitted)
        })
    }
    fn session_remove(
        &self,
        scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<(), session_store::SessionError>> {
        let scope = scope.clone();
        Box::pin(async move {
            let id = SessionId::new(id).map_err(|_| session_store::SessionError::InvalidRecord)?;
            if scope.authority.root().is_some() {
                self.authority_root(&scope, id.clone())
                    .await
                    .map_err(|_| session_store::SessionError::NotFound)?;
            }
            if let Some(stored) = self.sessions.load_component(&id).await.map_err(map_session_error)? {
                admit_scoped_session_record(&scope, id.as_str(), &stored.value)?;
            }
            self.sessions.remove(&id).await.map_err(map_session_error)
        })
    }
}

impl OauthBackend for NativeOauthBackend {
    fn oauth_load(
        &self,
        _scope: &StoreScope,
        provider: String,
    ) -> StorageFuture<'_, Result<Option<types::VersionedBytes>, oauth_store::OauthStoreError>> {
        Box::pin(async move {
            let key = provider_key(&provider)?;
            self.secrets.load(key).await.map(|stored| {
                stored.map(|stored| types::VersionedBytes {
                    value: stored.value,
                    revision: stored.revision,
                })
            })
        })
    }

    fn oauth_commit(
        &self,
        _scope: &StoreScope,
        provider: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> StorageFuture<'_, Result<Vec<u8>, oauth_store::OauthStoreError>> {
        Box::pin(async move {
            if value.len() > MAX_VALUE_BYTES {
                return Err(oauth_store::OauthStoreError::TooLarge);
            }
            let value = String::from_utf8(value).map_err(|_| oauth_store::OauthStoreError::InvalidRecord)?;
            let key = provider_key(&provider)?;
            self.secrets.commit(key, value, expected_revision).await
        })
    }

    fn oauth_remove(
        &self,
        _scope: &StoreScope,
        provider: String,
    ) -> StorageFuture<'_, Result<(), oauth_store::OauthStoreError>> {
        Box::pin(async move { self.secrets.remove(provider_key(&provider)?).await })
    }
}

/// Native `config-store`: the projection of the settings document, with
/// every admitted write going through the document first.
pub struct NativeConfigBackend {
    config: ConfigProjection,
    config_writer: Arc<dyn ConfigWriter>,
}

impl NativeConfigBackend {
    /// Adapts the projected native settings to the component config slot.
    #[must_use]
    pub const fn new(config: ConfigProjection, config_writer: Arc<dyn ConfigWriter>) -> Self {
        Self { config, config_writer }
    }
}

impl ConfigBackend for NativeConfigBackend {
    fn config_get(
        &self,
        _scope: &StoreScope,
        id: String,
    ) -> StorageFuture<'_, Result<Option<Vec<u8>>, config_store::ConfigError>> {
        Box::pin(async move { Ok(self.config.get(&id)) })
    }

    fn config_set(
        &self,
        _scope: &StoreScope,
        id: String,
        value: Vec<u8>,
    ) -> StorageFuture<'_, Result<(), config_store::ConfigError>> {
        Box::pin(async move {
            let update = admit_config_record(&id, &value)?;
            self.config_writer
                .write(update.clone())
                .await
                .map_err(map_config_write_error)?;
            self.config.apply(&update);
            Ok(())
        })
    }
}

/// Native `prompt-history`.
pub struct NativeHistoryBackend {
    history: Mutex<PromptHistoryStore>,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    cancel: CancelToken,
}

impl NativeHistoryBackend {
    /// Adapts the native prompt-history store to the component slot.
    #[must_use]
    pub fn new(history: PromptHistoryStore, clock: Arc<dyn Clock>, timer: Arc<dyn Timer>, cancel: CancelToken) -> Self {
        Self {
            history: Mutex::new(history),
            clock,
            timer,
            cancel,
        }
    }
}

impl HistoryBackend for NativeHistoryBackend {
    fn history_recent(
        &self,
        scope: &StoreScope,
        workspace_root: String,
        limit: u32,
    ) -> StorageFuture<'_, Result<Vec<String>, prompt_history::HistoryError>> {
        let workspace = scope.workspace().clone();
        Box::pin(async move {
            if workspace_root != workspace.as_str() {
                return Err(prompt_history::HistoryError::WriteFailed);
            }
            self.history
                .lock()
                .await
                .recent(&workspace_root, limit as usize)
                .await
                .map_err(map_history_error)?
                .into_iter()
                .map(|value| {
                    String::from_utf8(value.into_bytes()).map_err(|_| prompt_history::HistoryError::WriteFailed)
                })
                .collect()
        })
    }

    fn history_append(
        &self,
        scope: &StoreScope,
        timestamp_ms: i64,
        workspace_root: String,
        text: Vec<u8>,
    ) -> StorageFuture<'_, Result<prompt_history::AppendOutcome, prompt_history::HistoryError>> {
        let workspace = scope.workspace().clone();
        Box::pin(async move {
            if workspace_root != workspace.as_str() {
                return Err(prompt_history::HistoryError::WriteFailed);
            }
            let outcome = self
                .history
                .lock()
                .await
                .append(
                    UnixMillis::new(timestamp_ms),
                    &workspace_root,
                    &DurableBytes::new(text),
                    self.clock.as_ref(),
                    self.timer.as_ref(),
                    &self.cancel,
                )
                .await
                .map_err(map_history_error)?;
            Ok(match outcome {
                AppendOutcome::Appended | AppendOutcome::CompactionStale | AppendOutcome::CompactionIndeterminate => {
                    prompt_history::AppendOutcome::Appended
                }
                AppendOutcome::Duplicate => prompt_history::AppendOutcome::Duplicate,
                AppendOutcome::RecordTooLarge => prompt_history::AppendOutcome::RecordTooLarge,
            })
        })
    }

    fn history_clear(
        &self,
        scope: &StoreScope,
        workspace_root: String,
    ) -> StorageFuture<'_, Result<(), prompt_history::HistoryError>> {
        let workspace = scope.workspace().clone();
        Box::pin(async move {
            if workspace_root != workspace.as_str() {
                return Err(prompt_history::HistoryError::WriteFailed);
            }
            self.history
                .lock()
                .await
                .clear_workspace(&workspace_root, self.clock.as_ref(), self.timer.as_ref(), &self.cancel)
                .await
                .map_err(map_history_error)
        })
    }
}

fn map_config_write_error(error: NativeConfigWriteError) -> config_store::ConfigError {
    match error {
        NativeConfigWriteError::Invalid => config_store::ConfigError::Failed,
        NativeConfigWriteError::Unavailable => config_store::ConfigError::Unavailable,
        NativeConfigWriteError::Conflict => config_store::ConfigError::Failed,
    }
}

fn provider_key(provider: &str) -> Result<&'static str, oauth_store::OauthStoreError> {
    match provider {
        "gateway" | "vercel" | Profile::API_KEY_FILE => Ok(Profile::API_KEY_FILE),
        _ => Err(oauth_store::OauthStoreError::NotFound),
    }
}

async fn load_secret(
    secrets: &dyn SecretStore,
    key: &str,
) -> Result<Option<RevisionedSecret>, oauth_store::OauthStoreError> {
    secrets.load(key).await.map_err(map_secret_read_error).map(|value| {
        value.map(|value| RevisionedSecret {
            revision: ContentHash::of(value.as_bytes()).as_bytes().to_vec(),
            value: value.into_bytes(),
        })
    })
}

async fn commit_secret(
    secrets: &dyn SecretStore,
    key: &str,
    value: &str,
    expected_revision: Option<&[u8]>,
) -> Result<Vec<u8>, oauth_store::OauthStoreError> {
    let current = load_secret(secrets, key).await?;
    if current.as_ref().map(|stored| stored.revision.as_slice()) != expected_revision {
        return Err(oauth_store::OauthStoreError::RevisionConflict);
    }
    secrets.store(key, value).await.map_err(map_secret_write_error)?;
    Ok(ContentHash::of(value.as_bytes()).as_bytes().to_vec())
}

fn map_session_error(error: NativeEmbedSessionStoreError) -> session_store::SessionError {
    match error {
        NativeEmbedSessionStoreError::Unavailable => session_store::SessionError::Unavailable,
        NativeEmbedSessionStoreError::TooLarge => session_store::SessionError::TooLarge,
        NativeEmbedSessionStoreError::RevisionConflict => session_store::SessionError::RevisionConflict,
        NativeEmbedSessionStoreError::InvalidSessionId | NativeEmbedSessionStoreError::Malformed => {
            session_store::SessionError::InvalidRecord
        }
        NativeEmbedSessionStoreError::MigrationRequired => session_store::SessionError::Failed,
    }
}

fn map_history_error(error: PromptHistoryError) -> prompt_history::HistoryError {
    match error {
        PromptHistoryError::Busy | PromptHistoryError::LockUnsupported | PromptHistoryError::Unavailable => {
            prompt_history::HistoryError::Unavailable
        }
        PromptHistoryError::WriteFailed | PromptHistoryError::InvalidWorkspaceRoot => {
            prompt_history::HistoryError::WriteFailed
        }
    }
}

fn map_secret_read_error(error: SecretError) -> oauth_store::OauthStoreError {
    match error {
        SecretError::Unreadable | SecretError::Insecure => oauth_store::OauthStoreError::InvalidRecord,
        SecretError::WriteFailed(_) => oauth_store::OauthStoreError::Unavailable,
    }
}

fn map_secret_write_error(_error: SecretError) -> oauth_store::OauthStoreError {
    oauth_store::OauthStoreError::Failed
}

impl NativeSessionBackend {
    async fn validate_initial_child(
        &self,
        scope: &StoreScope,
        root: &SessionId,
        id: &SessionId,
    ) -> Result<(), crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError> {
        let admission = scope
            .authority
            .child(id)
            .ok_or(SchedulerTransactionError::Unauthorized)?;
        if self.authority_root(scope, admission.parent.clone()).await.ok().as_ref() != Some(root) {
            return Err(SchedulerTransactionError::Unauthorized);
        }
        let mut cap = self
            .sessions
            .session_store()
            .open_subagent_control_read_only(root)
            .await
            .map_err(|_| SchedulerTransactionError::Unavailable)?;
        let reservations = trogonai_harness_subagent::create_store::Store::new(&mut cap, root.clone())
            .load_optional()
            .await
            .map_err(transaction_create_store_load)?
            .ok_or(SchedulerTransactionError::Unauthorized)?;
        if !reservations.entries.contains(&admission.entry) {
            return Err(SchedulerTransactionError::Unauthorized);
        }
        let stored = self
            .sessions
            .load_encoded(id)
            .await
            .map_err(|_| SchedulerTransactionError::Unavailable)?
            .ok_or(SchedulerTransactionError::NotFound)?;
        admit_scoped_session_record(scope, id.as_str(), &stored.value)
            .map_err(|_| SchedulerTransactionError::Unauthorized)?;
        let state = trogonai_harness_session::durable_state_codec::decode_state(
            std::str::from_utf8(&stored.value).map_err(|_| SchedulerTransactionError::InvalidRecord)?,
            Default::default(),
        )
        .map_err(|_| SchedulerTransactionError::InvalidRecord)?;
        let parent = self
            .sessions
            .load_encoded(&admission.parent)
            .await
            .map_err(|_| SchedulerTransactionError::Unavailable)?
            .ok_or(SchedulerTransactionError::Unauthorized)?;
        let parent = trogonai_harness_session::durable_state_codec::decode_state(
            std::str::from_utf8(&parent.value).map_err(|_| SchedulerTransactionError::InvalidRecord)?,
            Default::default(),
        )
        .map_err(|_| SchedulerTransactionError::InvalidRecord)?;
        let expected_model = admission
            .configuration
            .model
            .as_ref()
            .unwrap_or(&parent.preferences.model);
        let expected_effort = admission
            .configuration
            .effort
            .as_ref()
            .unwrap_or(&parent.preferences.effort);
        if &state.preferences.model != expected_model
            || &state.preferences.effort != expected_effort
            || state.permission_state != trogonai_harness_permissions::session_state::SessionPermissions::new()
            || !state.history.turns().is_empty()
            || state.total_input_tokens != 0
            || state.total_output_tokens != 0
            || state.last_subagent_work_id.is_some()
            || state.recovery_checkpoint.is_some()
            || self
                .authority_bytes(id, true)
                .await
                .map_err(transaction_read_error)?
                .is_some()
        {
            return Err(SchedulerTransactionError::Unauthorized);
        }
        Ok(())
    }

    async fn authority_member(
        &self,
        scope: &crate::StoreScope,
        id: &SessionId,
    ) -> Result<(), crate::core::trogonstack::trogonai::authority_reads::ReadError> {
        if *self.account.get_or_init(|| scope.account_id()) != scope.account_id() {
            return Err(ReadError::Unauthorized);
        }
        let stored = self
            .sessions
            .load_encoded(id)
            .await
            .map_err(|_| ReadError::Unavailable)?
            .ok_or(ReadError::Unauthorized)?;
        admit_scoped_session_record(scope, id.as_str(), &stored.value).map_err(|_| ReadError::Unauthorized)?;
        Ok(())
    }
    async fn authority_bytes(
        &self,
        id: &SessionId,
        control: bool,
    ) -> Result<Option<Vec<u8>>, crate::core::trogonstack::trogonai::authority_reads::ReadError> {
        let mut cap = self
            .sessions
            .session_store()
            .open_subagent_control_read_only(id)
            .await
            .map_err(|_| ReadError::Unavailable)?;
        let name = ManagedName::new(if control { "control.json" } else { "communication.json" })
            .map_err(|_| ReadError::InvalidRecord)?;
        let file = match cap.open_file_read_only(ManagedChildKind::SubagentControl, &name).await {
            Ok(file) => file,
            Err(ChildStoreError::NotFound) => return Ok(None),
            Err(_) => return Err(ReadError::Unavailable),
        };
        let bytes = file
            .read_to_end(512 * 1024)
            .await
            .map_err(|_| ReadError::InvalidRecord)?;
        if control {
            trogonai_harness_subagent::control_store::decode_transport(&bytes, id)
                .map_err(|_| ReadError::InvalidRecord)?;
        } else {
            trogonai_harness_subagent::communication_store::decode_transport(&bytes, id)
                .map_err(|_| ReadError::InvalidRecord)?;
        }
        Ok(Some(bytes))
    }
    async fn authority_root(
        &self,
        scope: &crate::StoreScope,
        mut id: SessionId,
    ) -> Result<SessionId, crate::core::trogonstack::trogonai::authority_reads::ReadError> {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..1024 {
            if !seen.insert(id.clone()) {
                return Err(ReadError::InvalidRecord);
            }
            self.authority_member(scope, &id).await?;
            let Some(bytes) = self.authority_bytes(&id, true).await? else {
                return if scope.authority.root().as_ref() == Some(&id) {
                    Ok(id)
                } else {
                    Err(ReadError::Unauthorized)
                };
            };
            let record = trogonai_harness_subagent::control_store::decode_transport(&bytes, &id)
                .map_err(|_| ReadError::InvalidRecord)?;
            match record.parent_id {
                Some(parent) => id = parent,
                None => {
                    return if scope.authority.root().as_ref() == Some(&id) {
                        Ok(id)
                    } else {
                        Err(ReadError::Unauthorized)
                    };
                }
            }
        }
        Err(ReadError::InvalidRecord)
    }
}

fn transaction_read_error(
    e: crate::core::trogonstack::trogonai::authority_reads::ReadError,
) -> crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError {
    match e {
        AuthorityReadError::Unavailable => SchedulerTransactionError::Unavailable,
        AuthorityReadError::Unauthorized => SchedulerTransactionError::Unauthorized,
        AuthorityReadError::InvalidRecord => SchedulerTransactionError::InvalidRecord,
    }
}
struct NativeRecordTransaction {
    sessions: NativeEmbedSessionStore,
    _lock: Option<trogonai_harness_host::private_state::PrivateFileLock>,
    capability: trogonai_harness_session::child_store::SessionChildCapability,
    id: SessionId,
    writable: bool,
    reservation: bool,
    observed: [Option<Option<Vec<u8>>>; 4],
    authority: crate::persistence_authority::ScopeAuthority,
    scope_locks: [std::sync::Weak<trogonai_harness_host::private_state::PrivateFileLock>; 2],
}
impl crate::scheduler_transactions::TransactionBackend for NativeRecordTransaction {
    fn prepare_operation(
        &mut self,
        kind: crate::core::trogonstack::trogonai::scheduler_transactions::RecordKind,
        operation: String,
        child: String,
        timestamp_ms: i64,
    ) -> StorageFuture<'_, Result<String, crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError>>
    {
        Box::pin(self.prepare_application_operation(kind, operation, child, timestamp_ms))
    }
    fn acquire_lock(
        &mut self,
        kind: crate::core::trogonstack::trogonai::scheduler_transactions::RecordKind,
    ) -> StorageFuture<
        '_,
        Result<
            std::sync::Arc<trogonai_harness_host::private_state::PrivateFileLock>,
            crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError,
        >,
    > {
        Box::pin(async move {
            if !self.writable {
                return Err(SchedulerTransactionError::ReadOnly);
            }
            let host = self.sessions.host();
            let guard = match kind {
                SchedulerRecordKind::Control => {
                    trogonai_harness_subagent::control_store::Store::new(&mut self.capability, self.id.clone())
                        .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
                        .await
                        .map_err(|e| match e {
                            trogonai_harness_subagent::control_store::LockError::Busy => {
                                SchedulerTransactionError::Busy
                            }
                            trogonai_harness_subagent::control_store::LockError::Unsupported => {
                                SchedulerTransactionError::Unsupported
                            }
                            trogonai_harness_subagent::control_store::LockError::Child(e) => transaction_child_error(e),
                        })
                }
                SchedulerRecordKind::Ledger => {
                    trogonai_harness_subagent::communication_store::Store::new(&mut self.capability, self.id.clone())
                        .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
                        .await
                        .map_err(|e| match e {
                            trogonai_harness_subagent::communication_store::LockError::Busy => {
                                SchedulerTransactionError::Busy
                            }
                            trogonai_harness_subagent::communication_store::LockError::Unsupported => {
                                SchedulerTransactionError::Unsupported
                            }
                            trogonai_harness_subagent::communication_store::LockError::Child(e) => {
                                transaction_child_error(e)
                            }
                        })
                }
                SchedulerRecordKind::Managed => {
                    trogonai_harness_subagent::child_state::Store::new(&mut self.capability, self.id.clone())
                        .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
                        .await
                        .map_err(|e| match e {
                            trogonai_harness_subagent::child_state::StoreLockError::Busy => {
                                SchedulerTransactionError::Busy
                            }
                            trogonai_harness_subagent::child_state::StoreLockError::Unsupported => {
                                SchedulerTransactionError::Unsupported
                            }
                            trogonai_harness_subagent::child_state::StoreLockError::Child(e) => {
                                transaction_child_error(e)
                            }
                        })
                }
                SchedulerRecordKind::Reservation => Err(SchedulerTransactionError::Unauthorized),
            }?;
            let guard = std::sync::Arc::new(guard);
            self.scope_locks[usize::from(matches!(kind, SchedulerRecordKind::Managed))] =
                std::sync::Arc::downgrade(&guard);
            if matches!(kind, SchedulerRecordKind::Managed) {
                self.observed[3] = None;
            } else {
                self.observed[..3].fill(None);
            }
            Ok(guard)
        })
    }

    fn load(
        &mut self,
        kind: crate::core::trogonstack::trogonai::scheduler_transactions::RecordKind,
    ) -> StorageFuture<
        '_,
        Result<
            Option<crate::core::trogonstack::trogonai::authority_reads::DurableRecord>,
            crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError,
        >,
    > {
        Box::pin(async move {
            if matches!(kind, SchedulerRecordKind::Reservation) && !self.reservation {
                return Err(SchedulerTransactionError::Unauthorized);
            }
            let value = match kind {
                SchedulerRecordKind::Managed => Some(
                    trogonai_harness_subagent::child_state::render_registry(
                        &trogonai_harness_subagent::child_state::Store::new(&mut self.capability, self.id.clone())
                            .load()
                            .await
                            .map_err(|e| match e {
                                trogonai_harness_subagent::child_state::StoreLoadError::Child(e) => {
                                    transaction_child_error(e)
                                }
                                trogonai_harness_subagent::child_state::StoreLoadError::TooLarge => {
                                    SchedulerTransactionError::TooLarge
                                }
                                _ => SchedulerTransactionError::InvalidRecord,
                            })?,
                    )
                    .map_err(|_| SchedulerTransactionError::InvalidRecord)?
                    .into_bytes(),
                ),
                SchedulerRecordKind::Control => control_store::Store::new(&mut self.capability, self.id.clone())
                    .load_optional()
                    .await
                    .map_err(transaction_control_store_load)?
                    .map(|r| r.render().into_bytes()),
                SchedulerRecordKind::Ledger => communication_store::Store::new(&mut self.capability, self.id.clone())
                    .load_optional()
                    .await
                    .map_err(transaction_communication_store_load)?
                    .map(|r| {
                        communication_store::encode_transport(&r).map_err(|_| SchedulerTransactionError::InvalidRecord)
                    })
                    .transpose()?,
                SchedulerRecordKind::Reservation => create_store::Store::new(&mut self.capability, self.id.clone())
                    .load_optional()
                    .await
                    .map_err(transaction_create_store_load)?
                    .map(|r| r.render().into_bytes()),
            };
            let locked = self.scope_locks[usize::from(matches!(kind, SchedulerRecordKind::Managed))]
                .upgrade()
                .is_some()
                || (self._lock.is_some() && !matches!(kind, SchedulerRecordKind::Managed));
            if locked {
                self.observed[record_slot(kind)] = Some(value.clone());
            }
            Ok(value.map(|value| DurableRecord {
                session_id: self.id.as_str().to_owned(),
                value,
            }))
        })
    }
    fn save(
        &mut self,
        kind: crate::core::trogonstack::trogonai::scheduler_transactions::RecordKind,
        value: Vec<u8>,
    ) -> StorageFuture<'_, Result<(), crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError>>
    {
        Box::pin(async move {
            if matches!(kind, SchedulerRecordKind::Reservation) && !self.reservation {
                return Err(SchedulerTransactionError::Unauthorized);
            }
            if !self.writable {
                return Err(SchedulerTransactionError::ReadOnly);
            }
            let scoped_lock = self.scope_locks[usize::from(matches!(kind, SchedulerRecordKind::Managed))].upgrade();
            if scoped_lock.is_none() && (self._lock.is_none() || matches!(kind, SchedulerRecordKind::Managed)) {
                return Err(SchedulerTransactionError::Unauthorized);
            }
            if value.len() > 512 * 1024 {
                return Err(SchedulerTransactionError::TooLarge);
            }
            let expected = self.observed[record_slot(kind)]
                .clone()
                .ok_or(SchedulerTransactionError::Unauthorized)?;
            let actual = self.load(kind).await?.map(|r| r.value);
            if actual != expected {
                return Err(SchedulerTransactionError::Busy);
            }
            let saved_value = value.clone();
            let result = match kind {
                SchedulerRecordKind::Managed => {
                    let record = trogonai_harness_subagent::child_state::parse_registry(
                        std::str::from_utf8(&value).map_err(|_| SchedulerTransactionError::InvalidRecord)?,
                        self.id.as_str(),
                    )
                    .map_err(|_| SchedulerTransactionError::InvalidRecord)?;
                    let current =
                        trogonai_harness_subagent::child_state::Store::new(&mut self.capability, self.id.clone())
                            .load()
                            .await
                            .map_err(|_| SchedulerTransactionError::InvalidRecord)?;
                    for child in &record.children {
                        let prior = current.children.iter().find(|c| c.id == child.id);
                        let changes_issuance = prior.is_none_or(|p| {
                            p.kind != child.kind
                                || (child.active.is_some() && p.active != child.active)
                                || child.work_generation > p.work_generation
                        });
                        if changes_issuance
                            && (self.authority.managed(&child.id).as_ref() != Some(child)
                                || self.authority.managed_was_issued(child))
                        {
                            return Err(SchedulerTransactionError::Unauthorized);
                        }
                    }
                    trogonai_harness_subagent::child_state::Store::new(&mut self.capability, self.id.clone())
                        .save(&record)
                        .await
                        .map_err(|e| match e {
                            trogonai_harness_subagent::child_state::StoreSaveError::Child(e) => {
                                transaction_child_error(e)
                            }
                            trogonai_harness_subagent::child_state::StoreSaveError::IdentityMismatch => {
                                SchedulerTransactionError::IdentityMismatch
                            }
                            trogonai_harness_subagent::child_state::StoreSaveError::TooLarge => {
                                SchedulerTransactionError::TooLarge
                            }
                            _ => SchedulerTransactionError::InvalidRecord,
                        })
                }
                SchedulerRecordKind::Control => {
                    let record =
                        control_store::decode_transport(&value, &self.id).map_err(transaction_control_store_load)?;
                    let current = control_store::Store::new(&mut self.capability, self.id.clone())
                        .load_optional()
                        .await
                        .map_err(transaction_control_store_load)?;
                    match current {
                        Some(current) => {
                            if !control_transition_preserves_receipts(&current, &record) {
                                return Err(SchedulerTransactionError::Unauthorized);
                            }
                            if record.parent_id != current.parent_id {
                                return Err(SchedulerTransactionError::Unauthorized);
                            }
                            if record.configuration != current.configuration
                                && self.authority.control(&self.id).as_ref() != Some(&record.configuration)
                            {
                                return Err(SchedulerTransactionError::Unauthorized);
                            }
                        }
                        None => {
                            let admitted = self.authority.child(&self.id);
                            let allowed = admitted.as_ref().is_some_and(|a| {
                                record.parent_id.as_ref() == Some(&a.parent) && record.configuration == a.configuration
                            }) || (record.parent_id.is_none()
                                && self.authority.root().as_ref() == Some(&self.id)
                                && self.authority.control(&self.id).as_ref() == Some(&record.configuration));
                            if !allowed {
                                return Err(SchedulerTransactionError::Unauthorized);
                            }
                        }
                    }
                    control_store::Store::new(&mut self.capability, self.id.clone())
                        .save(&record)
                        .await
                        .map_err(|e| match e {
                            control_store::SaveError::Child(e) => transaction_child_error(e),
                            control_store::SaveError::IdentityMismatch => SchedulerTransactionError::IdentityMismatch,
                            control_store::SaveError::TooLarge => SchedulerTransactionError::TooLarge,
                            control_store::SaveError::Inconsistent => SchedulerTransactionError::InvalidRecord,
                        })
                }
                SchedulerRecordKind::Ledger => {
                    let record = communication_store::decode_transport(&value, &self.id)
                        .map_err(transaction_communication_store_load)?;
                    let current = communication_store::Store::new(&mut self.capability, self.id.clone())
                        .load_optional()
                        .await
                        .map_err(transaction_communication_store_load)?
                        .unwrap_or_else(|| trogonai_harness_subagent::communication::Ledger::new(self.id.clone()));
                    for approval in record.approvals() {
                        let previous = current.approvals().iter().find(|a| a.id == approval.id);
                        if let Some(previous) = previous {
                            if previous.status() != ApprovalStatus::Pending
                                && approval.status() == ApprovalStatus::Pending
                            {
                                return Err(SchedulerTransactionError::Unauthorized);
                            }
                            let mut identity = approval.clone();
                            identity.resolution = previous.resolution;
                            if &identity != previous {
                                return Err(SchedulerTransactionError::Unauthorized);
                            }
                        }
                        if matches!(
                            approval.status(),
                            ApprovalStatus::AllowedOnce | ApprovalStatus::AllowedAlways
                        ) && previous != Some(approval)
                            && (previous.is_none_or(|p| p.status() != ApprovalStatus::Pending)
                                || self.authority.approval(&approval.id).as_ref() != Some(approval))
                        {
                            return Err(SchedulerTransactionError::Unauthorized);
                        }
                    }
                    if record.authority_generation() != current.authority_generation()
                        || record.authority_grants() != current.authority_grants()
                    {
                        if self.authority.root().as_ref() != Some(&self.id) {
                            return Err(SchedulerTransactionError::Unauthorized);
                        }
                        let mut approved = current.clone();
                        let permits = self.authority.grants();
                        let proposed = record.authority_grants().grants();
                        if proposed.iter().any(|grant| {
                            !current.authority_grants().grants().contains(grant) && !permits.contains(grant)
                        }) {
                            return Err(SchedulerTransactionError::Unauthorized);
                        }
                        let grants = trogonai_harness_subagent::communication::AdmissionGrants::new(proposed.to_vec())
                            .map_err(|_| SchedulerTransactionError::Unauthorized)?;
                        approved
                            .apply_always_grants(&grants)
                            .map_err(|_| SchedulerTransactionError::Unauthorized)?;
                        if approved.authority_generation() != record.authority_generation()
                            || approved.authority_grants() != record.authority_grants()
                        {
                            return Err(SchedulerTransactionError::Unauthorized);
                        }
                    }
                    communication_store::Store::new(&mut self.capability, self.id.clone())
                        .save(&record)
                        .await
                        .map_err(|e| match e {
                            communication_store::SaveError::Child(e) => transaction_child_error(e),
                            communication_store::SaveError::IdentityMismatch => {
                                SchedulerTransactionError::IdentityMismatch
                            }
                            communication_store::SaveError::TooLarge => SchedulerTransactionError::TooLarge,
                            communication_store::SaveError::Invalid => SchedulerTransactionError::InvalidRecord,
                            communication_store::SaveError::CapacityExceeded => {
                                SchedulerTransactionError::CapacityExceeded
                            }
                        })
                }
                SchedulerRecordKind::Reservation => {
                    let record =
                        create_store::decode_transport(&value, &self.id).map_err(transaction_create_store_load)?;
                    let current = create_store::Store::new(&mut self.capability, self.id.clone())
                        .load_optional()
                        .await
                        .map_err(transaction_create_store_load)?;
                    let prior = current
                        .clone()
                        .unwrap_or_else(|| create_store::Record::new(self.id.clone()));
                    let prepared = self
                        .authority
                        .application(|app| app.prepare_reservations(&prior, &record))
                        .map_err(|_| SchedulerTransactionError::Unauthorized)?;
                    for entry in &record.entries {
                        if current.as_ref().is_some_and(|c| c.entries.contains(entry)) {
                            continue;
                        }
                        if self.authority.child(&entry.child_id).as_ref().map(|a| &a.entry) != Some(entry) {
                            return Err(SchedulerTransactionError::Unauthorized);
                        }
                    }
                    let saved = create_store::Store::new(&mut self.capability, self.id.clone())
                        .save(&record)
                        .await
                        .map_err(|e| match e {
                            create_store::SaveError::Child(e) => transaction_child_error(e),
                            create_store::SaveError::IdentityMismatch => SchedulerTransactionError::IdentityMismatch,
                            create_store::SaveError::TooLarge(_) => SchedulerTransactionError::TooLarge,
                        });
                    if saved.is_ok() {
                        self.authority
                            .application(|app| {
                                app.reservations_committed(prepared);
                                Ok(())
                            })
                            .map_err(|_| SchedulerTransactionError::CommitIndeterminate)?;
                    }
                    saved
                }
            };
            if result.is_ok() {
                match kind {
                    SchedulerRecordKind::Control => self.authority.configuration_committed(&self.id),
                    SchedulerRecordKind::Ledger => {
                        if let Ok(ledger) = communication_store::decode_transport(&saved_value, &self.id) {
                            for approval in ledger.approvals() {
                                if matches!(
                                    approval.status(),
                                    trogonai_harness_subagent::communication::ApprovalStatus::AllowedOnce
                                        | trogonai_harness_subagent::communication::ApprovalStatus::AllowedAlways
                                ) {
                                    self.authority.approval_committed(&approval.id);
                                }
                            }
                        }
                    }
                    SchedulerRecordKind::Managed | SchedulerRecordKind::Reservation => {
                        let reservations = create_store::Store::new(&mut self.capability, self.id.clone())
                            .load_optional()
                            .await;
                        let registry =
                            trogonai_harness_subagent::child_state::Store::new(&mut self.capability, self.id.clone())
                                .load()
                                .await;
                        if let (Ok(Some(reservations)), Ok(registry)) = (reservations, registry) {
                            self.authority.scheduler_committed(&reservations, &registry);
                            for child in &registry.children {
                                self.authority.managed_committed(child);
                            }
                        }
                    }
                }
            }
            self.observed[record_slot(kind)] = if result.is_ok() { Some(Some(saved_value)) } else { None };
            result
        })
    }
}

fn record_slot(kind: crate::core::trogonstack::trogonai::scheduler_transactions::RecordKind) -> usize {
    match kind {
        SchedulerRecordKind::Control => 0,
        SchedulerRecordKind::Ledger => 1,
        SchedulerRecordKind::Reservation => 2,
        SchedulerRecordKind::Managed => 3,
    }
}

fn transaction_child_error(
    e: trogonai_harness_session::child_store::ChildStoreError,
) -> crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError {
    match e {
        ChildStoreError::ReadOnly => SchedulerTransactionError::ReadOnly,
        ChildStoreError::CommitIndeterminate => SchedulerTransactionError::CommitIndeterminate,
        ChildStoreError::PathUnsafe => SchedulerTransactionError::PathUnsafe,
        ChildStoreError::PermissionsUnsupported => SchedulerTransactionError::PermissionsUnsupported,
        ChildStoreError::LockBusy => SchedulerTransactionError::Busy,
        ChildStoreError::LockUnsupported => SchedulerTransactionError::Unsupported,
        ChildStoreError::LockCancelled => SchedulerTransactionError::Cancelled,
        _ => SchedulerTransactionError::Unavailable,
    }
}
fn transaction_control_store_load(
    e: trogonai_harness_subagent::control_store::LoadError,
) -> crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError {
    match e {
        ControlStoreLoadError::UnsupportedSchema(v) => SchedulerTransactionError::UnsupportedSchema(v),
        ControlStoreLoadError::TooLarge => SchedulerTransactionError::TooLarge,
        ControlStoreLoadError::Child(e) => transaction_child_error(e),
        _ => SchedulerTransactionError::InvalidRecord,
    }
}
fn transaction_communication_store_load(
    e: trogonai_harness_subagent::communication_store::LoadError,
) -> crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError {
    match e {
        CommunicationStoreLoadError::UnsupportedSchema(v) => SchedulerTransactionError::UnsupportedSchema(v),
        CommunicationStoreLoadError::TooLarge => SchedulerTransactionError::TooLarge,
        CommunicationStoreLoadError::Child(e) => transaction_child_error(e),
        _ => SchedulerTransactionError::InvalidRecord,
    }
}
fn transaction_create_store_load(
    e: trogonai_harness_subagent::create_store::LoadError,
) -> crate::core::trogonstack::trogonai::scheduler_transactions::TransactionError {
    match e {
        CreateStoreLoadError::UnsupportedSchema(v) => SchedulerTransactionError::UnsupportedSchema(v),
        CreateStoreLoadError::TooLarge => SchedulerTransactionError::TooLarge,
        CreateStoreLoadError::Child(e) => transaction_child_error(e),
        _ => SchedulerTransactionError::InvalidRecord,
    }
}

fn relationship_error(e: trogonai_harness_subagent::relationship_index::IndexError) -> wit::IndexError {
    match e {
        RelationshipIndexError::SessionNotFound => wit::IndexError::SessionNotFound,
        RelationshipIndexError::InvalidCursor => wit::IndexError::InvalidCursor,
        RelationshipIndexError::StaleCursor => wit::IndexError::StaleCursor,
        RelationshipIndexError::LockBusy => wit::IndexError::LockBusy,
        RelationshipIndexError::LockUnsupported => wit::IndexError::LockUnsupported,
        RelationshipIndexError::Cancelled => wit::IndexError::Cancelled,
        RelationshipIndexError::InvalidIndex => wit::IndexError::InvalidIndex,
        RelationshipIndexError::PathUnsafe => wit::IndexError::PathUnsafe,
        RelationshipIndexError::CommitIndeterminate => wit::IndexError::CommitIndeterminate,
        RelationshipIndexError::RecoveryRequired => wit::IndexError::RecoveryRequired,
        RelationshipIndexError::StoreUnavailable => wit::IndexError::StoreUnavailable,
        RelationshipIndexError::GenerationExhausted => wit::IndexError::GenerationExhausted,
        RelationshipIndexError::SlotExhausted => wit::IndexError::SlotExhausted,
    }
}

fn control_transition_preserves_receipts(
    current: &trogonai_harness_subagent::control_store::Record,
    next: &trogonai_harness_subagent::control_store::Record,
) -> bool {
    if next.generation < current.generation
        || next.model_epoch_high < current.model_epoch_high
        || next.human_epoch_high < current.human_epoch_high
        || next.model_replay_floor < current.model_replay_floor
        || next.human_replay_floor < current.human_replay_floor
        || next.next_event_sequence < current.next_event_sequence
        || next.events_evicted_through < current.events_evicted_through
        || next.notification_cursor < current.notification_cursor
        || (current.legacy_replay_closed && !next.legacy_replay_closed)
        || (current.queue_evicted && !next.queue_evicted)
        || next.created_at_ms != current.created_at_ms
        || next.updated_at_ms < current.updated_at_ms
    {
        return false;
    }
    for event in &current.events {
        if event.sequence > next.events_evicted_through && !next.events.iter().any(|held| held == event) {
            return false;
        }
    }
    for receipt in &current.operations {
        if let Some(held) = next.operations.iter().find(|held| held.id == receipt.id) {
            if held != receipt {
                return false;
            }
        } else {
            let retired = receipt.identity.as_ref().is_some_and(|identity| {
                let floor = match identity.source {
                    OperationIdentitySource::Model => next.model_replay_floor,
                    OperationIdentitySource::Human => next.human_replay_floor,
                };
                identity.epoch < floor
            });
            let closed_legacy = receipt.identity.is_none() && next.legacy_replay_closed;
            if !retired && !closed_legacy {
                return false;
            }
        }
    }
    for message in &current.queue {
        let Some(held) = next.queue.iter().find(|held| held.id == message.id) else {
            if !next.queue_evicted {
                return false;
            }
            continue;
        };
        if held.source_id != message.source_id
            || held.content != message.content
            || held.root_user_intent_context != message.root_user_intent_context
            || held.root_user_evidence != message.root_user_evidence
            || held.created_at_ms != message.created_at_ms
            || (matches!(
                message.status,
                QueueStatus::Completed | QueueStatus::Failed | QueueStatus::Cancelled
            ) && held != message)
        {
            return false;
        }
    }
    true
}

fn validate_permission_transition(
    scope: &StoreScope,
    id: &SessionId,
    current: Option<&[u8]>,
    next: &[u8],
) -> Result<(), session_store::SessionError> {
    let current_permissions = current
        .map(|current| {
            trogonai_harness_session::durable_state_codec::decode_state(
                crate::durable_state_text(std::str::from_utf8(current).map_err(|_| SessionStoreError::InvalidRecord)?)
                    .as_ref(),
                Default::default(),
            )
            .map(|state| state.permission_state)
            .map_err(|_| SessionStoreError::InvalidRecord)
        })
        .transpose()?
        .unwrap_or_default();
    let next = trogonai_harness_session::durable_state_codec::decode_state(
        crate::durable_state_text(std::str::from_utf8(next).map_err(|_| SessionStoreError::InvalidRecord)?).as_ref(),
        Default::default(),
    )
    .map_err(|_| SessionStoreError::InvalidRecord)?;
    if current_permissions != next.permission_state
        && scope.authority.permissions(id).as_ref() != Some(&next.permission_state)
    {
        return Err(SessionStoreError::InvalidRecord);
    }
    Ok(())
}

struct ComponentWriter {
    stopped: bool,
    writer: trogonai_harness_session::native_embed::NativeEmbedWriter,
    scope: StoreScope,
}
impl crate::WriterBackend for ComponentWriter {
    fn load(&mut self) -> StorageFuture<'_, Result<types::VersionedBytes, session_store::SessionError>> {
        Box::pin(async move {
            let value = self.writer.load().await.map_err(map_session_error)?;
            Ok(types::VersionedBytes {
                value: value.value,
                revision: value.revision.as_bytes().to_vec(),
            })
        })
    }
    fn commit(
        &mut self,
        value: Vec<u8>,
        expected: Vec<u8>,
    ) -> StorageFuture<'_, Result<Vec<u8>, session_store::SessionError>> {
        Box::pin(async move {
            if self.stopped {
                return Err(session_store::SessionError::Unavailable);
            }
            let result = async {
                let id = self.writer.id().clone();
                admit_scoped_session_record(&self.scope, id.as_str(), &value)?;
                let expected = parse_session_revision(expected)?;
                let current = self.writer.load().await.map_err(map_session_error)?;
                validate_permission_transition(&self.scope, &id, Some(&current.value), &value)?;
                let result = self
                    .writer
                    .commit(&value, &expected)
                    .await
                    .map(|r| r.as_bytes().to_vec())
                    .map_err(map_session_error);
                if result.is_ok() {
                    self.scope.authority.permissions_committed(&id);
                }
                result
            }
            .await;
            self.stopped |= result.is_err();
            result
        })
    }
}

struct ComponentStartup {
    sessions: trogonai_harness_session::native_embed::NativeEmbedSessionStore,
    writable: trogonai_harness_session::loaded_writable::LoadedWritableSession,
}
impl crate::session_writers::StartupBackend for ComponentStartup {
    fn park(mut self: Box<Self>) {
        self.writable.log_mut().park();
    }
    fn discard(self: Box<Self>) -> StorageFuture<'static, Result<(), session_store::SessionError>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                futures_executor::block_on(self.sessions.session_store().discard_pristine_native_session(
                    trogonai_harness_session::native_writable::NativeWritableSession::from_conversation(self.writable),
                    self.sessions.host().tracer,
                ));
            })
            .await
            .map_err(|_| session_store::SessionError::Unavailable)
        })
    }
}

#[cfg(test)]
mod application_receipts_tests;
#[cfg(test)]
mod application_tests;
#[cfg(test)]
mod tests;
