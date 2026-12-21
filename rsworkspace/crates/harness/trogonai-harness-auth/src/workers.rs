//! Background preparation, refresh, and inventory work.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use async_trait::async_trait;
use trogonai_harness_host::{CancelToken, Tracer, trace_log};
use trogonai_harness_types::{CredentialSource, ProviderId};

use crate::auth_transition::ProviderSwitchIntent;
use crate::credential_types::{CredentialError, SelectedCredential};
use crate::picker::CREDENTIAL_SOURCE_ORDER;

/// What probing one source for inventory found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceInventoryProbe {
    /// The source answered that it holds a credential.
    Present,
    /// The source is not there.
    Absent,
    /// The source's storage could not be asked.
    Unavailable,
}

/// Where a session looks for the credentials a machine holds.
///
/// They are two questions about the same set of places, and one thing answers both, so they are
/// one trait here.
#[async_trait]
pub trait CredentialDirectory: Sync {
    /// Whether this source has anything to offer, without taking it.
    async fn source_exists(&self, source: CredentialSource) -> bool;

    /// Probes one source for inventory, distinguishing absent from unreadable.
    async fn probe_source(&self, source: CredentialSource) -> SourceInventoryProbe {
        if self.source_exists(source).await {
            SourceInventoryProbe::Present
        } else {
            SourceInventoryProbe::Absent
        }
    }

    /// Reads the credential this source holds, renewing it if that is what it
    /// takes.
    ///
    /// # Errors
    ///
    /// [`CredentialError`] when the source is there but could not be read.
    async fn load_source(
        &self,
        source: CredentialSource,
        cancel: &CancelToken,
    ) -> Result<Option<SelectedCredential>, CredentialError>;
}

/// Where a source-inventory refresh is headed once it finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InventoryRefreshDestination {
    /// The credential picker.
    AuthPicker,
    /// The provider picker, opened for sign-in.
    ProviderPickerLogin,
    /// The provider picker, opened from a command.
    ProviderPickerCommand,
}

/// Which provider an inventory refresh was started for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InventoryRefreshAction {
    /// The provider route the refresh is preparing.
    pub provider: ProviderId,
    /// Where the refreshed inventory should land.
    pub destination: InventoryRefreshDestination,
}

impl InventoryRefreshAction {
    /// An inventory refresh for the auth picker on one provider route.
    #[must_use]
    pub const fn auth_picker(provider: ProviderId) -> Self {
        Self {
            provider,
            destination: InventoryRefreshDestination::AuthPicker,
        }
    }
}

/// Whether a source-inventory refresh could start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InventoryRefreshStart {
    /// A worker is running the probe now.
    Started,
    /// Another refresh is already in flight.
    Busy,
    /// Spawning the worker failed.
    Failed,
}

/// What a finished source-inventory refresh produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InventoryRefreshResult {
    /// The probe finished and the inventory was applied.
    Ready(InventoryRefreshAction),
    /// The probe failed before the inventory could be updated.
    Failed(InventoryRefreshAction),
}

/// Whether prompt-credential refresh should run or could start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptCredentialRefreshStart {
    /// Nothing refreshable is selected.
    NotNeeded,
    /// A worker is running the refresh now.
    Started,
    /// Another refresh is already in flight.
    Pending,
    /// Spawning the worker failed.
    Failed,
}

/// What a prompt-credential refresh poll finds.
#[derive(Debug)]
pub enum PromptCredentialRefreshPoll {
    /// No refresh was started or the last result was taken.
    Idle,
    /// The worker has not finished yet.
    Pending,
    /// A renewed credential is ready to adopt.
    Ready(SelectedCredential),
    /// Renewal failed or nothing usable came back.
    Failed {
        /// The source that was being refreshed.
        source: CredentialSource,
        /// Why renewal did not produce a credential.
        error: CredentialError,
    },
}

impl PromptCredentialRefreshPoll {
    /// Drops a ready credential when the poll value is discarded.
    pub fn clear(&mut self) {
        *self = Self::Idle;
    }
}

/// Why provider preparation is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderPreparationIntent {
    /// Switching or activating one provider route.
    Provider {
        /// The route being prepared.
        target: ProviderId,
        /// Whether sign-in may be offered when nothing is stored.
        allow_login: bool,
        /// Why the switch was requested.
        origin: ProviderSwitchIntent,
        /// Another route to try when preparation fails.
        fallback: Option<ProviderId>,
    },
    /// Choosing a team during provider preparation.
    Team {
        /// Which team row was chosen.
        index: usize,
        /// Whether gateway activation should follow.
        activate_gateway: bool,
    },
}

/// Everything the provider-preparation worker needs besides live handles.
#[derive(Debug, Clone)]
pub struct ProviderPreparationInput {
    /// Why preparation is running.
    pub intent: ProviderPreparationIntent,
    /// Where to fetch the picker catalog.
    pub models_path: String,
    /// A preferred credential source for gateway preparation.
    pub preferred_source: Option<CredentialSource>,
    /// The primary model saved for the route, when known.
    pub primary_model: Option<String>,
    /// The model the picker should prefer, when known.
    pub preferred_model: Option<String>,
    /// A credential already resolved that preparation should reuse.
    pub candidate: Option<SelectedCredential>,
}

impl ProviderPreparationInput {
    /// The provider route this preparation is for.
    #[must_use]
    pub fn target(&self) -> ProviderId {
        match self.intent {
            ProviderPreparationIntent::Provider { target, .. } => target,
            ProviderPreparationIntent::Team { .. } => ProviderId::Gateway,
        }
    }
}

/// One catalog row returned by picker preparation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedCatalogEntry {
    /// The model identifier.
    pub id: String,
    /// The model type string from the catalog.
    pub model_type: String,
}

/// What the catalog fetch produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedCatalog {
    /// Models the picker may show.
    Catalog(Vec<PreparedCatalogEntry>),
    /// The fetch failed for a reason other than cancellation.
    Failed,
}

/// The finished provider-preparation payload.
#[derive(Debug)]
pub struct ProviderPreparationResult {
    /// The inputs the worker owned.
    pub input: ProviderPreparationInput,
    /// The credential preparation produced, if any.
    pub credential: Option<SelectedCredential>,
    /// The catalog fetch result, if one ran.
    pub catalog: Option<PreparedCatalog>,
    /// Whether cancellation was requested before the worker finished.
    pub cancelled: bool,
}

/// Whether provider preparation could start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderPreparationStart {
    /// A worker is running preparation now.
    Started,
    /// Preparation is already in flight.
    InProgress,
    /// Spawning the worker failed.
    Failed,
}

/// Detected sources split into what is offered and what could not be read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceInventory {
    /// Sources that answered present.
    pub available: crate::picker::SourceSet,
    /// Sources whose storage could not be asked.
    pub unavailable: crate::picker::SourceSet,
}

/// Probes every ordered source and records present versus unavailable storage.
pub async fn detect_source_inventory(
    directory: &(impl CredentialDirectory + ?Sized),
) -> Result<SourceInventory, CredentialError> {
    let mut inventory = SourceInventory::default();
    for source in CREDENTIAL_SOURCE_ORDER {
        match directory.probe_source(source).await {
            SourceInventoryProbe::Present => inventory.available.insert(source),
            SourceInventoryProbe::Absent => {}
            SourceInventoryProbe::Unavailable => inventory.unavailable.insert(source),
        }
    }
    Ok(inventory)
}

/// Background tasks owned by one auth session.
#[derive(Default)]
pub struct AuthWorkers {
    provider_preparation: Option<ProviderPreparationHandle>,
    prompt_credential_refresh: Option<PromptCredentialRefreshHandle>,
    inventory_refresh: Option<InventoryRefreshHandle>,
}

impl std::fmt::Debug for AuthWorkers {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AuthWorkers")
            .field("provider_preparation_pending", &self.provider_preparation.is_some())
            .field(
                "prompt_credential_refresh_pending",
                &self.prompt_credential_refresh.is_some(),
            )
            .field("inventory_refresh_pending", &self.inventory_refresh.is_some())
            .finish()
    }
}

impl AuthWorkers {
    /// Whether provider preparation is still running.
    #[must_use]
    pub fn provider_preparation_pending(&self) -> bool {
        self.provider_preparation.is_some()
    }

    /// Whether a source-inventory refresh is still running.
    #[must_use]
    pub fn source_inventory_refresh_active(&self) -> bool {
        self.inventory_refresh.is_some()
    }

    /// Starts provider preparation when none is already running.
    pub fn begin_provider_preparation<F>(&mut self, tracer: &Tracer, work: F) -> ProviderPreparationStart
    where
        F: FnOnce(CancelToken) -> ProviderPreparationResult + Send + 'static,
    {
        if self.provider_preparation.is_some() {
            return ProviderPreparationStart::InProgress;
        }
        self.cancel_prompt_credential_refresh();
        match BackgroundTask::spawn(work) {
            Ok(task) => {
                self.provider_preparation = Some(ProviderPreparationHandle { task });
                ProviderPreparationStart::Started
            }
            Err(error) => {
                trace_log!(tracer, "auth", "provider preparation spawn failed err={error}");
                ProviderPreparationStart::Failed
            }
        }
    }

    /// Requests cancellation of in-flight provider preparation.
    pub fn cancel_provider_preparation(&mut self, tracer: &Tracer) -> bool {
        let Some(handle) = self.provider_preparation.as_ref() else {
            return false;
        };
        handle.task.cancel();
        trace_log!(tracer, "auth", "provider preparation cancelled");
        true
    }

    /// Takes a finished provider-preparation result once.
    pub fn take_provider_preparation(&mut self) -> Option<ProviderPreparationResult> {
        let handle = self.provider_preparation.as_ref()?;
        if !handle.task.is_done() {
            return None;
        }
        let handle = self.provider_preparation.take()?;
        handle.task.join().ok()
    }

    /// Abandons in-flight provider preparation and joins its worker.
    pub fn stop_provider_preparation(&mut self) {
        if let Some(handle) = self.provider_preparation.take() {
            handle.task.cancel();
            let _ = handle.task.join();
        }
    }

    /// Starts probing source inventory on a worker thread.
    pub fn begin_source_inventory_refresh<F>(
        &mut self,
        action: InventoryRefreshAction,
        tracer: &Tracer,
        work: F,
    ) -> InventoryRefreshStart
    where
        F: FnOnce(CancelToken) -> Result<SourceInventory, CredentialError> + Send + 'static,
    {
        if self.inventory_refresh.is_some() {
            return InventoryRefreshStart::Busy;
        }
        match BackgroundTask::spawn(work) {
            Ok(task) => {
                self.inventory_refresh = Some(InventoryRefreshHandle { action, task });
                InventoryRefreshStart::Started
            }
            Err(error) => {
                trace_log!(tracer, "auth", "inventory refresh spawn failed err={error}");
                InventoryRefreshStart::Failed
            }
        }
    }

    /// Takes a finished inventory refresh once.
    pub fn take_source_inventory_refresh(
        &mut self,
    ) -> Option<(InventoryRefreshAction, Result<SourceInventory, CredentialError>)> {
        let handle = self.inventory_refresh.as_ref()?;
        if !handle.task.is_done() {
            return None;
        }
        let action = handle.action;
        let handle = self.inventory_refresh.take()?;
        Some((
            action,
            handle.task.join().unwrap_or(Err(CredentialError::StorageUnavailable)),
        ))
    }

    /// Starts renewing the credential in use before a prompt, when needed.
    pub fn begin_prompt_credential_refresh<F>(&mut self, work: F) -> PromptCredentialRefreshStart
    where
        F: FnOnce(CancelToken) -> Result<Option<SelectedCredential>, CredentialError> + Send + 'static,
    {
        if cfg!(target_arch = "wasm32") {
            return PromptCredentialRefreshStart::NotNeeded;
        }
        if self.prompt_credential_refresh.is_some() {
            return PromptCredentialRefreshStart::Pending;
        }
        match BackgroundTask::spawn(work) {
            Ok(task) => {
                self.prompt_credential_refresh = Some(PromptCredentialRefreshHandle { task });
                PromptCredentialRefreshStart::Started
            }
            Err(_) => PromptCredentialRefreshStart::Failed,
        }
    }

    /// Polls the prompt-credential refresh worker.
    pub fn poll_prompt_credential_refresh(&mut self, source: CredentialSource) -> PromptCredentialRefreshPoll {
        let Some(handle) = self.prompt_credential_refresh.as_ref() else {
            return PromptCredentialRefreshPoll::Idle;
        };
        if !handle.task.is_done() {
            return PromptCredentialRefreshPoll::Pending;
        }
        let handle = self.prompt_credential_refresh.take().expect("still present");
        match handle.task.join() {
            Ok(Ok(Some(credential))) => PromptCredentialRefreshPoll::Ready(credential),
            Ok(Ok(None)) => PromptCredentialRefreshPoll::Failed {
                source,
                error: CredentialError::StorageUnavailable,
            },
            Ok(Err(error)) => PromptCredentialRefreshPoll::Failed { source, error },
            Err(_) => PromptCredentialRefreshPoll::Failed {
                source,
                error: CredentialError::StorageUnavailable,
            },
        }
    }

    /// Cancels and joins an in-flight prompt-credential refresh.
    pub fn cancel_prompt_credential_refresh(&mut self) {
        if let Some(handle) = self.prompt_credential_refresh.take() {
            handle.task.cancel();
            let _ = handle.task.join();
        }
    }
}

struct ProviderPreparationHandle {
    task: BackgroundTask<ProviderPreparationResult>,
}

struct PromptCredentialRefreshHandle {
    task: BackgroundTask<Result<Option<SelectedCredential>, CredentialError>>,
}

struct InventoryRefreshHandle {
    action: InventoryRefreshAction,
    task: BackgroundTask<Result<SourceInventory, CredentialError>>,
}

struct BackgroundTask<T> {
    cancel: CancelToken,
    done: Arc<AtomicBool>,
    result: Arc<std::sync::Mutex<Option<T>>>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("background worker could not be started")]
struct SpawnError;

impl<T: Send + 'static> BackgroundTask<T> {
    fn spawn<F>(work: F) -> Result<Self, SpawnError>
    where
        F: FnOnce(CancelToken) -> T + Send + 'static,
    {
        if cfg!(target_arch = "wasm32") {
            return Err(SpawnError);
        }
        let cancel = CancelToken::new();
        let done = Arc::new(AtomicBool::new(false));
        let result = Arc::new(std::sync::Mutex::new(None));
        let worker_cancel = cancel.clone();
        let worker_done = Arc::clone(&done);
        let worker_result = Arc::clone(&result);
        let thread = thread::Builder::new()
            .name("trogonai-auth-worker".to_owned())
            .spawn(move || {
                let value = work(worker_cancel);
                *worker_result.lock().expect("worker result lock") = Some(value);
                worker_done.store(true, Ordering::Release);
            })
            .map_err(|_| SpawnError)?;
        Ok(Self {
            cancel,
            done,
            result,
            thread: Some(thread),
        })
    }

    fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    fn cancel(&self) {
        self.cancel.cancel();
    }

    fn join(self) -> Result<T, SpawnError> {
        if let Some(thread) = self.thread {
            let _ = thread.join();
        }
        self.result.lock().expect("worker result lock").take().ok_or(SpawnError)
    }
}

#[cfg(test)]
mod tests;
