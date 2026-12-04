//! What a live session holds while it is being held.
//!
//! Canonical history is never truncated. `context_history_start` is where the
//! copy a model is shown begins, and it moves forward when a conversation is
//! compacted; the turns before it are still there, and a person asking what was
//! said still gets all of it.

use std::collections::BTreeSet;
use std::sync::Arc;

use trogonai_harness_host::PrivateStore;
use trogonai_harness_images::history_catalog::{ImageCatalog, ImageCatalogError};
use trogonai_harness_permissions::session_state::{ApplyStatus, ConfirmedRuleEvent, SessionPermissions};
use trogonai_harness_types::ImageAttachment;
use trogonai_harness_types::config::ConversationLanguage;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};

use crate::compaction::snapshot_owned_context_history;
use crate::language::infer_conversation_language;
use crate::web_fetch_artifacts::{Store as ArtifactStore, StoreError as ArtifactStoreError};

/// A restored session's context history started past the end of its history.
///
/// A session file naming a start beyond what it also holds is describing a
/// history that was cut down after the pointer into it was written, and there is
/// no reading of it that is not a guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a restored session's context history starts past the end of its history")]
pub struct InvalidContextHistoryStartError;

/// The former name of [`InvalidContextHistoryStartError`].
pub type InvalidContextHistoryStart = InvalidContextHistoryStartError;

/// Where this session's fetched bytes are, when there is anywhere.
///
/// A session with no artifact directory is not a broken session: fetching a page
/// that has to be written down is the only thing that needs one, and a session
/// that never does is unaffected. So the refusal is carried rather than raised,
/// and the one caller that needs the directory is the one that reports it.
pub enum WebFetchArtifacts {
    /// Nobody has asked for a directory yet.
    Unconfigured,
    /// The directory is open and holds what this session has fetched.
    Ready(ArtifactStore),
    /// The directory would not open, and this is what it said.
    Unavailable(ArtifactStoreError),
}

/// Everything a restore hands the runtime.
///
/// One value with defaults says the same thing without leaving a caller to remember which
/// overload carries permissions.
#[derive(Debug, Clone, Default)]
pub struct RestoredSession {
    /// The language the conversation was being held in.
    pub language: ConversationLanguage,
    /// Every turn the session file held.
    pub history: Vec<HistoryTurn>,
    /// Where the copy shown to a model begins.
    pub context_history_start: usize,
    /// The rules a person had confirmed.
    pub permissions: SessionPermissions,
}

impl RestoredSession {
    /// A restore of a whole history, from its beginning, with no rules.
    #[must_use]
    pub fn new(language: ConversationLanguage, history: Vec<HistoryTurn>) -> Self {
        Self {
            language,
            history,
            context_history_start: 0,
            permissions: SessionPermissions::new(),
        }
    }

    /// The same restore, showing a model only what follows `start`.
    #[must_use]
    pub fn with_context_history_start(mut self, start: usize) -> Self {
        self.context_history_start = start;
        self
    }

    /// The same restore, carrying the rules a person confirmed.
    #[must_use]
    pub fn with_permissions(mut self, permissions: SessionPermissions) -> Self {
        self.permissions = permissions;
        self
    }
}

/// A session, as it stands right now.
pub struct SessionRuntime {
    history: Arc<Vec<HistoryTurn>>,
    context_notices: BTreeSet<String>,
    web_fetch_artifacts: WebFetchArtifacts,
    conversation_language: ConversationLanguage,
    permissions: SessionPermissions,
    max_history_turns: usize,
    context_history_start: usize,
    unversioned_history_len: usize,
    /// True when restored history references shell handles this process does not own.
    has_stale_shell_handles: bool,
}

impl SessionRuntime {
    /// A session that has said nothing yet.
    #[must_use]
    pub fn new(max_history_turns: usize) -> Self {
        Self {
            history: Arc::new(Vec::new()),
            context_notices: BTreeSet::new(),
            web_fetch_artifacts: WebFetchArtifacts::Unconfigured,
            conversation_language: ConversationLanguage::default(),
            permissions: SessionPermissions::new(),
            max_history_turns,
            context_history_start: 0,
            unversioned_history_len: 0,
            has_stale_shell_handles: false,
        }
    }

    /// Whether restored history references shell handles this process does not own.
    #[must_use]
    pub const fn has_stale_shell_handles(&self) -> bool {
        self.has_stale_shell_handles
    }

    /// Records whether restored history references shell handles this process does not own.
    pub fn set_has_stale_shell_handles(&mut self, has_stale: bool) {
        self.has_stale_shell_handles = has_stale;
    }

    /// Transfers the pending warning only when an admitted turn can retain it.
    pub fn take_stale_shell_warning(&mut self) -> bool {
        std::mem::take(&mut self.has_stale_shell_handles)
    }

    /// Returns guidance when its owning turn was not admitted.
    pub fn return_stale_shell_warning(&mut self, warning: bool) {
        self.has_stale_shell_handles |= warning;
    }

    /// Empties the session back to one that has just been started.
    pub fn reset(&mut self) {
        self.clear_web_fetch_artifacts();
        self.permissions = SessionPermissions::new();
        self.clear_history();
        self.clear_context_notices();
        self.conversation_language = ConversationLanguage::default();
        self.has_stale_shell_handles = false;
    }

    /// Fills the session with what a session file held.
    ///
    /// # Errors
    ///
    /// [`InvalidContextHistoryStartError`] when the start is past the end of the
    /// history, in which case nothing is restored.
    pub fn restore(&mut self, restored: RestoredSession) -> Result<(), InvalidContextHistoryStartError> {
        if restored.context_history_start > restored.history.len() {
            return Err(InvalidContextHistoryStartError);
        }
        self.clear_web_fetch_artifacts();
        self.clear_history();
        self.clear_context_notices();
        self.conversation_language = restored.language;
        self.has_stale_shell_handles = false;
        self.history = Arc::new(restored.history);
        self.context_history_start = restored.context_history_start;
        self.permissions = restored.permissions;
        self.unversioned_history_len = if self
            .history
            .first()
            .is_some_and(crate::history_messages::is_current_compaction_checkpoint)
        {
            0
        } else {
            self.history.len()
        };
        Ok(())
    }

    /// The rules a person has confirmed in this session.
    #[must_use]
    pub const fn permissions(&self) -> &SessionPermissions {
        &self.permissions
    }

    /// Applies a confirmed change, and says what became of it.
    pub fn apply_permission_event(&mut self, event: &ConfirmedRuleEvent) -> ApplyStatus {
        let outcome = self.permissions.apply(event);
        let status = outcome.status();
        if let Some(next) = outcome.applied() {
            self.permissions = next;
        }
        status
    }

    /// Installs a set of rules built somewhere else.
    pub fn set_permissions(&mut self, permissions: SessionPermissions) {
        self.permissions = permissions;
    }

    /// Opens the directory this session's fetched bytes are written into.
    ///
    /// A directory that will not open leaves the session working and the reason
    /// on record, which is what [`Self::web_fetch_artifact_error`] answers with.
    pub async fn configure_web_fetch_artifacts(&mut self, session_dir: &PrivateStore, session_path: &str) {
        self.clear_web_fetch_artifacts();
        self.web_fetch_artifacts = match ArtifactStore::open(session_dir, session_path).await {
            Ok(store) => WebFetchArtifacts::Ready(store),
            Err(error) => WebFetchArtifacts::Unavailable(error),
        };
    }

    /// Forgets the artifact directory, and any reason there was not one.
    pub fn clear_web_fetch_artifacts(&mut self) {
        self.web_fetch_artifacts = WebFetchArtifacts::Unconfigured;
    }

    /// The artifact directory, when one opened.
    #[must_use]
    pub const fn web_fetch_artifact_store(&self) -> Option<&ArtifactStore> {
        match &self.web_fetch_artifacts {
            WebFetchArtifacts::Ready(store) => Some(store),
            WebFetchArtifacts::Unconfigured | WebFetchArtifacts::Unavailable(_) => None,
        }
    }

    /// The artifact directory, for writing into it.
    pub const fn web_fetch_artifact_store_mut(&mut self) -> Option<&mut ArtifactStore> {
        match &mut self.web_fetch_artifacts {
            WebFetchArtifacts::Ready(store) => Some(store),
            WebFetchArtifacts::Unconfigured | WebFetchArtifacts::Unavailable(_) => None,
        }
    }

    /// Why there is no artifact directory, when a refusal is the reason.
    #[must_use]
    pub const fn web_fetch_artifact_error(&self) -> Option<&ArtifactStoreError> {
        match &self.web_fetch_artifacts {
            WebFetchArtifacts::Unavailable(error) => Some(error),
            WebFetchArtifacts::Unconfigured | WebFetchArtifacts::Ready(_) => None,
        }
    }

    /// Answers true the first time this session is told a given notice.
    ///
    /// The size and the ceiling are part of the rendered notice, so a condition
    /// that changes is a notice that has not been claimed and is said again. The
    /// reference remembers a hash of the text; this remembers the text, so two
    /// notices that hash alike cannot silence one another.
    pub fn claim_context_notice(&mut self, notice: &str) -> bool {
        self.context_notices.insert(notice.to_owned())
    }

    /// Forgets which notices this session has already said.
    pub fn clear_context_notices(&mut self) {
        self.context_notices.clear();
    }

    /// Every turn this session holds.
    #[must_use]
    pub fn history(&self) -> &[HistoryTurn] {
        self.history.as_slice()
    }

    /// Drops every turn, and with them the place a model's copy started.
    pub fn clear_history(&mut self) {
        Arc::make_mut(&mut self.history).clear();
        self.context_history_start = 0;
        self.unversioned_history_len = 0;
    }

    /// Whether anything remains that compaction could fold away.
    #[must_use]
    pub fn has_context_to_compact(&self) -> bool {
        self.history
            .iter()
            .any(|turn| !matches!(turn, HistoryTurn::CompactedSummary(_)))
    }

    /// Prepares a turn for commit without appending it yet.
    #[must_use]
    pub fn prepare_history_entry(&self, turn: HistoryTurn) -> HistoryTurn {
        turn
    }

    /// Projects the canonical history that committing a prepared turn would
    /// produce, without changing the live session.
    #[must_use]
    pub fn snapshot_history_with_prepared_entry(&self, turn: &HistoryTurn) -> Vec<HistoryTurn> {
        let mut history = self.history.as_ref().clone();
        if crate::history_messages::is_current_compaction_checkpoint(turn) {
            history.clear();
        }
        history.push(turn.clone());
        history
    }

    /// Appends a turn that was prepared earlier.
    pub fn commit_prepared_history_entry(&mut self, turn: HistoryTurn) {
        if crate::history_messages::is_current_compaction_checkpoint(&turn) {
            Arc::make_mut(&mut self.history).clear();
            self.unversioned_history_len = 0;
        }
        Arc::make_mut(&mut self.history).push(turn);
        if matches!(self.history.last(), Some(HistoryTurn::CompactedSummary(_)))
            && self
                .history
                .last()
                .is_some_and(crate::history_messages::is_current_compaction_checkpoint)
        {
            self.unversioned_history_len = 0;
        }
    }

    /// How many turns this session holds.
    #[must_use]
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// Where the copy shown to a model begins.
    #[must_use]
    pub const fn context_history_start(&self) -> usize {
        self.context_history_start
    }

    /// How many turns the leading summary stands in for.
    #[must_use]
    pub fn compacted_turn_count(&self) -> usize {
        match self.history.first() {
            Some(HistoryTurn::CompactedSummary(summary)) => summary.removed_turn_count,
            _ => 0,
        }
    }

    /// How many times this session has been compacted.
    #[must_use]
    pub fn compaction_count(&self) -> usize {
        match self.history.first() {
            Some(HistoryTurn::CompactedSummary(summary)) => summary.compaction_count,
            _ => 0,
        }
    }

    /// A copy of every turn, for whoever is going to write them down.
    #[must_use]
    pub fn snapshot_history(&self) -> Vec<HistoryTurn> {
        self.history.as_ref().clone()
    }

    /// Shares immutable committed history with a live fork.
    #[must_use]
    pub fn shared_history(&self) -> Arc<Vec<HistoryTurn>> {
        Arc::clone(&self.history)
    }

    /// Restores a structurally shared history snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidContextHistoryStartError`] when `context_start` is past
    /// the shared history.
    pub fn restore_shared_history(
        &mut self,
        history: Arc<Vec<HistoryTurn>>,
        context_start: usize,
    ) -> Result<(), InvalidContextHistoryStartError> {
        if context_start > history.len() {
            return Err(InvalidContextHistoryStartError);
        }
        self.history = history;
        self.context_history_start = context_start;
        self.unversioned_history_len = self.history.len();
        Ok(())
    }

    /// Every image this session's history and its unsent turn authorize.
    ///
    /// # Errors
    ///
    /// Returns [`ImageCatalogError`] when an attachment carries id zero or two
    /// attachments claim the same id.
    pub fn snapshot_image_catalog(
        &self,
        current_images: &[ImageAttachment],
    ) -> Result<ImageCatalog, ImageCatalogError> {
        ImageCatalog::collect(&self.history, current_images)
    }

    /// The history a model is shown, compacted to what it may hold.
    #[must_use]
    pub fn snapshot_context_history(&self) -> Vec<HistoryTurn> {
        snapshot_owned_context_history(&self.history, self.context_history_start, self.max_history_turns)
    }

    /// Adds a turn to the session.
    pub fn append_history_entry(&mut self, turn: HistoryTurn) {
        let prepared = self.prepare_history_entry(turn);
        self.commit_prepared_history_entry(prepared);
    }

    /// Adds a turn the model answered without touching anything.
    pub fn append_assistant_history_turn(&mut self, user: &str, assistant: &str) {
        Arc::make_mut(&mut self.history).push(HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new(user),
            assistant,
        ))));
    }

    /// Settles the conversation's language from what a user just said.
    pub fn set_conversation_language_from_user_message(&mut self, text: &str) {
        self.conversation_language = infer_conversation_language(text, &self.conversation_language);
    }

    /// The language the conversation is being held in.
    #[must_use]
    pub const fn conversation_language(&self) -> &ConversationLanguage {
        &self.conversation_language
    }

    /// The last thing the model actually said.
    #[must_use]
    pub fn last_assistant_reply(&self) -> Option<&str> {
        self.history
            .iter()
            .rev()
            .filter_map(|turn| match turn {
                HistoryTurn::Assistant(entry) => Some(entry.assistant.as_str()),
                _ => None,
            })
            .find(|assistant| !assistant.is_empty())
    }

    /// The summary standing in for whatever has been compacted away.
    #[must_use]
    pub fn last_summary(&self) -> Option<&str> {
        self.history.iter().find_map(|turn| match turn {
            HistoryTurn::CompactedSummary(entry) => Some(entry.summary.as_str()),
            _ => None,
        })
    }

    /// Compacts everything but the newest turn out of what a model is shown.
    ///
    /// A session holding one turn or none is left alone: there is nothing to
    /// summarize that is not also the thing being answered.
    pub fn force_compaction(&mut self) {
        if self.history.len() <= 1 {
            return;
        }
        self.context_history_start = self.history.len() - 1;
    }
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
