//! The prompt history available to one application run.

use crate::constants::PROMPT_HISTORY_RUNTIME_TRACE_SCOPE as TRACE_SCOPE;
use std::sync::Arc;

use trogonai_harness_host::{CancelToken, Clock, PrivateStore, Timer, Tracer, trace_log};
use trogonai_harness_types::UnixMillis;

use crate::durable::DurableBytes;
use crate::prompt_history::{AppendOutcome, PromptHistoryError, PromptHistoryProvider, PromptHistoryStore};

/// Whether a prompt history backend is available to this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InitializeOutcome {
    /// Prompts can be loaded and written.
    Available,
    /// No prompt history backend could be opened.
    Unavailable,
}

/// What happened when an accepted prompt was offered to history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecordOutcome {
    /// The prompt was appended.
    Appended,
    /// The newest stored prompt was already identical.
    Duplicate,
    /// The prompt was too large for the history format.
    RecordTooLarge,
    /// Recording is disabled by preference.
    SkippedDisabled,
    /// No writable history is available.
    SkippedUnavailable,
    /// The first failure in the current failure interval should be shown.
    Warning,
    /// A repeated failure should only be traced.
    TraceOnly,
}

/// Host capabilities used while changing prompt history.
#[derive(Clone, Copy)]
pub struct PromptHistoryContext<'host> {
    /// Time source used while waiting for the history lock.
    pub clock: &'host dyn Clock,
    /// Timer used while waiting for the history lock.
    pub timer: &'host dyn Timer,
    /// Cancellation signal for a lock wait.
    pub cancel: &'host CancelToken,
    /// Trace destination for non-fatal history failures.
    pub tracer: &'host Tracer,
}

enum Backend {
    Store(PromptHistoryStore),
    Provider(Arc<dyn PromptHistoryProvider>),
}

/// The prompt history state owned by one application run.
///
/// The built-in store and an embedder-provided backend are the same capability
/// here. Keeping one backend makes the provider preference explicit instead of
/// retaining an unused store beside it.
pub struct PromptHistoryRuntime {
    enabled: bool,
    loaded_count: usize,
    backend: Option<Backend>,
    append_warning_active: bool,
    writes_available: bool,
    last_append_error: Option<PromptHistoryError>,
}

impl Default for PromptHistoryRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl PromptHistoryRuntime {
    /// Creates a runtime with prompt history enabled but not yet available.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            enabled: true,
            loaded_count: 0,
            backend: None,
            append_warning_active: false,
            writes_available: false,
            last_append_error: None,
        }
    }

    /// Opens the built-in history, or keeps an already installed provider.
    ///
    /// `display_path` is the user-facing name of the history file. The private
    /// store is capability-based and deliberately carries no path of its own.
    pub async fn initialize(
        &mut self,
        home: Option<&PrivateStore>,
        display_path: impl Into<String>,
        enabled: bool,
        store_allowed: bool,
        tracer: &Tracer,
    ) -> InitializeOutcome {
        self.reset_run_state(enabled);
        if matches!(self.backend, Some(Backend::Provider(_))) {
            self.writes_available = true;
            return InitializeOutcome::Available;
        }
        self.backend = None;
        let Some(home) = home.filter(|_| store_allowed) else {
            return InitializeOutcome::Unavailable;
        };
        match PromptHistoryStore::open(home, display_path).await {
            Ok(store) => {
                self.backend = Some(Backend::Store(store));
                self.writes_available = true;
                InitializeOutcome::Available
            }
            Err(error) => {
                trace_log!(tracer, TRACE_SCOPE, "store initialization unavailable err={}", error);
                InitializeOutcome::Unavailable
            }
        }
    }

    /// Installs an embedder-provided history backend.
    pub fn initialize_with_provider(
        &mut self,
        enabled: bool,
        provider: Arc<dyn PromptHistoryProvider>,
    ) -> InitializeOutcome {
        self.reset_run_state(enabled);
        self.backend = Some(Backend::Provider(provider));
        self.writes_available = true;
        InitializeOutcome::Available
    }

    /// Whether ordinary loading and recording are enabled.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// How many entries the last ordinary load returned.
    #[must_use]
    pub const fn loaded_count(&self) -> usize {
        self.loaded_count
    }

    /// Loads the newest prompts for `workspace_root`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns the backend's [`PromptHistoryError`] when enabled history cannot
    /// be read.
    pub async fn load_recent(
        &mut self,
        workspace_root: &str,
        limit: usize,
    ) -> Result<Vec<DurableBytes>, PromptHistoryError> {
        if !self.enabled {
            self.loaded_count = 0;
            return Ok(Vec::new());
        }
        let entries = self.load_recent_including_disabled(workspace_root, limit).await?;
        self.loaded_count = entries.len();
        Ok(entries)
    }

    /// Offers one accepted prompt to the available history.
    pub async fn record_accepted(
        &mut self,
        timestamp: UnixMillis,
        workspace_root: &str,
        text: &DurableBytes,
        context: PromptHistoryContext<'_>,
    ) -> RecordOutcome {
        if !self.enabled {
            return RecordOutcome::SkippedDisabled;
        }
        if self.backend.is_none() || !self.writes_available {
            return RecordOutcome::SkippedUnavailable;
        }

        let outcome = match self.backend.as_mut().expect("availability checked") {
            Backend::Store(store) => {
                store
                    .append(
                        timestamp,
                        workspace_root,
                        text,
                        context.clock,
                        context.timer,
                        context.cancel,
                    )
                    .await
            }
            Backend::Provider(provider) => provider.append(timestamp, workspace_root, text).await,
        };
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                trace_log!(
                    context.tracer,
                    TRACE_SCOPE,
                    "append failed bytes={} err={}",
                    text.as_bytes().len(),
                    error
                );
                if error == PromptHistoryError::LockUnsupported {
                    self.writes_available = false;
                }
                self.last_append_error = Some(error);
                if self.append_warning_active {
                    return RecordOutcome::TraceOnly;
                }
                self.append_warning_active = true;
                return RecordOutcome::Warning;
            }
        };

        self.append_warning_active = false;
        self.last_append_error = None;
        match outcome {
            AppendOutcome::Appended => RecordOutcome::Appended,
            AppendOutcome::Duplicate => RecordOutcome::Duplicate,
            AppendOutcome::RecordTooLarge => RecordOutcome::RecordTooLarge,
            AppendOutcome::CompactionStale => {
                trace_log!(context.tracer, TRACE_SCOPE, "compaction stale after append");
                RecordOutcome::Appended
            }
            AppendOutcome::CompactionIndeterminate => {
                trace_log!(context.tracer, TRACE_SCOPE, "compaction indeterminate after append");
                RecordOutcome::Appended
            }
        }
    }

    /// Clears this workspace even when ordinary history use is disabled.
    ///
    /// # Errors
    ///
    /// Returns [`PromptHistoryError::Unavailable`] when there is no backend,
    /// [`PromptHistoryError::LockUnsupported`] after locking was found to be
    /// unsupported, or the backend's own refusal.
    pub async fn clear_workspace(
        &mut self,
        workspace_root: &str,
        context: PromptHistoryContext<'_>,
    ) -> Result<(), PromptHistoryError> {
        let backend = self.backend.as_mut().ok_or(PromptHistoryError::Unavailable)?;
        if !self.writes_available {
            return Err(PromptHistoryError::LockUnsupported);
        }
        match backend {
            Backend::Store(store) => {
                store
                    .clear_workspace(workspace_root, context.clock, context.timer, context.cancel)
                    .await?
            }
            Backend::Provider(provider) => provider.clear_workspace(workspace_root).await?,
        }
        self.loaded_count = 0;
        Ok(())
    }

    /// Disables ordinary history loading and recording.
    pub const fn disable(&mut self) {
        self.enabled = false;
    }

    /// Keeps a startup read failure from changing the person's preference while
    /// preventing later writes to a backend whose state is unknown.
    pub const fn disable_writes(&mut self) {
        self.writes_available = false;
    }

    /// Enables ordinary history loading and recording.
    pub const fn enable(&mut self) {
        self.enabled = true;
    }

    /// What to call this history when telling somebody where it lives.
    #[must_use]
    pub fn display_path(&self) -> Option<&str> {
        match self.backend.as_ref()? {
            Backend::Store(store) => Some(store.display_path()),
            Backend::Provider(provider) => provider.display_name(),
        }
    }

    /// Why the latest append failed, if no append has succeeded since.
    #[must_use]
    pub const fn last_append_error(&self) -> Option<&PromptHistoryError> {
        self.last_append_error.as_ref()
    }

    /// Loads history without consulting the enabled preference.
    ///
    /// This is the read used after clearing while recording is disabled.
    ///
    /// # Errors
    ///
    /// Returns the backend's [`PromptHistoryError`] when history cannot be
    /// read.
    pub async fn load_recent_including_disabled(
        &mut self,
        workspace_root: &str,
        limit: usize,
    ) -> Result<Vec<DurableBytes>, PromptHistoryError> {
        match self.backend.as_mut() {
            Some(Backend::Store(store)) => store.recent(workspace_root, limit).await,
            Some(Backend::Provider(provider)) => provider.recent(workspace_root, limit).await,
            None => Ok(Vec::new()),
        }
    }

    fn reset_run_state(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.loaded_count = 0;
        self.append_warning_active = false;
        self.last_append_error = None;
        self.writes_available = false;
    }
}

#[cfg(test)]
#[path = "prompt_history_runtime_tests.rs"]
mod tests;
