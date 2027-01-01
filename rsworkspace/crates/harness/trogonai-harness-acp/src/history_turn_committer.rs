//! Where a finished turn's session state reaches storage, once the runtime's
//! own history already carries it.
//!
//! [`crate::wasm_sessions::WasmSessionBackend`] implements it over its
//! [`crate::wasm_sessions::WasmSessionStore`], calling the same
//! `commit_wasm_session_locked` a model change already commits through. A
//! native session is handed [`NoCommitter`] instead: unlike the wasm backend,
//! [`crate::native_sessions::NativeSessionBackend`] holds a
//! `Box<dyn LegacyImageRepair>` and so cannot hand a session-open a fresh,
//! cheap handle to itself the way a clone of the wasm backend's store can;
//! there is nothing for the native arm to commit through in any case, so a
//! unit value answering the trait's own `Unsupported` default is what the
//! seam is for a native session, named here rather than left unwritten so
//! "recognises the seam but has nothing to commit through it" is a state the
//! type system can see.

use async_trait::async_trait;
use thiserror::Error;

use trogonai_harness_types::history::HistoryTurn;

use crate::active_session::ActiveSessionState;
use crate::server::ServerHost;

/// Why a history turn's session state did not reach where this arm keeps it.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HistoryTurnCommitError {
    /// This arm keeps nothing a history turn commits into.
    #[error("this session has nowhere this arm commits a history turn to")]
    Unsupported,
    /// The wasm arm's store refused the write, or the session had nothing
    /// wasm to write.
    #[error(transparent)]
    Wasm(#[from] crate::wasm_sessions::WasmCommitError),
}

/// Whoever can take a session's state further than its own runtime history,
/// once a finished turn is already appended to it.
#[async_trait(?Send)]
pub trait HistoryTurnCommitter {
    /// Session-scoped storage for provider-accepted replacements when there is
    /// no native log. A backend without trusted storage leaves this unset.
    fn adopted_transcripts(
        &self,
        _id: &trogonai_harness_types::SessionId,
    ) -> Option<std::rc::Rc<dyn trogonai_harness_agent::model_call_hook::AdoptedTranscripts>> {
        None
    }

    /// Persist the contract under the session write lock before accepting work.
    async fn commit_task_contract(
        &self,
        _session: &ActiveSessionState,
        _host: &ServerHost,
        _record: trogonai_harness_session::task_contract::TaskContractRecord,
    ) -> Result<(), HistoryTurnCommitError> {
        Err(HistoryTurnCommitError::Unsupported)
    }

    /// Replaces the portable session's recovery checkpoint under its write lock.
    /// Unsupported stores must refuse rather than acknowledge persistence.
    async fn commit_recovery_checkpoint(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        checkpoint: Option<trogonai_harness_session::durable_state::RecoveryCheckpoint>,
    ) -> Result<(), HistoryTurnCommitError> {
        let _ = (session, host, checkpoint);
        Err(HistoryTurnCommitError::Unsupported)
    }

    /// Persists an accepted reply before the history turn commits.
    /// Unsupported stores must reject rather than acknowledge persistence.
    async fn commit_reply_usage(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        reply: &trogonai_harness_session::reply_usage::ReplyUsage,
    ) -> Result<(), HistoryTurnCommitError> {
        let _ = (session, host, reply);
        Err(HistoryTurnCommitError::Unsupported)
    }

    /// Persists the runtime's replacement context without ending an open turn.
    /// The caller already holds the session write lock.
    async fn commit_context_history(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
    ) -> Result<(), HistoryTurnCommitError> {
        let _ = (session, host);
        Err(HistoryTurnCommitError::Unsupported)
    }

    /// Commits `session`'s current state - `turn` already appended to its
    /// runtime history by the caller - to wherever this arm keeps a session
    /// durable.
    ///
    /// The caller must already hold `session.log`'s write lock, the same one
    /// [`crate::active_session::ActiveSessionState::log`] guards a native
    /// write with: the wasm arm writes under that same lock rather than
    /// taking it again, so a caller that has not taken it first deadlocks
    /// the wasm arm rather than racing it.
    ///
    /// # Errors
    ///
    /// [`HistoryTurnCommitError`] when this arm has nowhere to commit to, or
    /// the store it does have refused the write.
    async fn commit_history_turn(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        turn: &HistoryTurn,
    ) -> Result<(), HistoryTurnCommitError> {
        let _ = (session, host, turn);
        Err(HistoryTurnCommitError::Unsupported)
    }
}

/// The committer a session with nowhere this arm keeps a history turn is
/// handed: every [`HistoryTurnCommitter`] method it answers is the trait's
/// own default.
///
/// A native session's log write already carries a finished turn inline in
/// [`crate::prompt::history_turn::persist_acp_history_turn`]'s writable-log
/// branch, so this is what a native session is actually handed as its
/// committer; see the module docs for why [`crate::native_sessions::NativeSessionBackend`]
/// itself is not.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCommitter;

impl HistoryTurnCommitter for NoCommitter {}

#[cfg(test)]
mod tests;
