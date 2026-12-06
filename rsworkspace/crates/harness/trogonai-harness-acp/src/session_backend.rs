//! The session store an ACP connection runs over: the native session
//! directory or the web core's embedder-hosted store.
//!
//! A handler works on the connection's whole state, frame sink included, and
//! the dispatch loop is one task on the thread that owns the connection, so
//! the futures here are not `Send`.

use async_trait::async_trait;
use thiserror::Error;
use trogonai_harness_session::writable::commit::CommitError;

use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, ProviderId, SessionId};

use crate::active_session::ActiveSessionState;
use crate::jsonrpc::Message;
use crate::server::{ServerHost, ServerState};
use crate::wire::SessionMethods;

/// Why a session method could not be handled.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SessionBackendError {
    /// This arm does not carry the method.
    #[error("the session method is not available on this host")]
    Unsupported,
    /// The answer could not reach the client.
    #[error("{0}")]
    Write(String),
}

/// Why the session's model preference did not reach its store.
#[derive(Debug, Error)]
pub enum ModelCommitError {
    /// The model is not one a session can be written with.
    #[error("the model is not one a session can carry")]
    InvalidModel,
    /// The session has nothing to write to.
    #[error("the session's model preference has nowhere to be written")]
    PersistenceUnavailable,
    /// The session directory refused or lost the write.
    #[error(transparent)]
    Commit(#[from] CommitError),
}

impl ModelCommitError {
    /// Whether the connection can no longer be trusted after this failure:
    /// `modelCommitFailureTerminatesConnection`.
    ///
    /// A commit whose outcome cannot be told leaves the log and the session's
    /// idea of its model possibly disagreeing, and the only safe answer is to
    /// end the connection so the next one replays the log.
    #[must_use]
    pub const fn terminates_connection(&self) -> bool {
        matches!(
            self,
            Self::Commit(CommitError::Indeterminate | CommitError::CompactionIndeterminate)
        )
    }
}

/// The session operations one arm of the server carries.
///
/// Every session method defaults to [`SessionBackendError::Unsupported`], so
/// an arm implements only what it has, and the null implementor nothing.
#[async_trait(?Send)]
pub trait SessionBackend<Transport> {
    /// What this arm answers a method it does not carry with.
    fn unsupported_message(&self) -> &'static str;

    /// The optional session methods this arm answers, which `initialize`
    /// advertises. Defaults to none, as the methods themselves default to
    /// [`SessionBackendError::Unsupported`].
    fn session_methods(&self) -> SessionMethods {
        SessionMethods::NONE
    }

    /// Whether `session/set_config_option` replies include a provider picker.
    fn includes_provider_config_option(&self) -> bool {
        !cfg!(target_arch = "wasm32")
    }

    /// `libtrogonai/new`.
    ///
    /// # Errors
    ///
    /// As [`SessionBackend::new_session`].
    async fn new_libtrogonai_session(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        let _ = (state, msg);
        Err(SessionBackendError::Unsupported)
    }

    /// `session/new`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionBackendError::Unsupported`] when this arm does not
    /// carry the method, or what the sink said when the answer was lost.
    async fn new_session(&self, state: &mut ServerState<Transport>, msg: &Message) -> Result<(), SessionBackendError> {
        let _ = (state, msg);
        Err(SessionBackendError::Unsupported)
    }

    /// Prepares the canonical identity selected by a host-confirmed journal claim.
    /// The backend must retain any existing revision and defer new record writes.
    async fn open_claimed_session(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
        identity: &SessionId,
    ) -> Result<(), SessionBackendError> {
        let _ = (state, msg, identity);
        Err(SessionBackendError::Unsupported)
    }

    /// `session/load`.
    ///
    /// # Errors
    ///
    /// As [`SessionBackend::new_session`].
    async fn load_session(&self, state: &mut ServerState<Transport>, msg: &Message) -> Result<(), SessionBackendError> {
        let _ = (state, msg);
        Err(SessionBackendError::Unsupported)
    }

    /// `session/resume`.
    ///
    /// # Errors
    ///
    /// As [`SessionBackend::new_session`].
    async fn resume_session(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        let _ = (state, msg);
        Err(SessionBackendError::Unsupported)
    }

    /// `session/close`.
    ///
    /// # Errors
    ///
    /// As [`SessionBackend::new_session`].
    async fn close_session(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        let _ = (state, msg);
        Err(SessionBackendError::Unsupported)
    }

    /// `session/list`.
    ///
    /// # Errors
    ///
    /// As [`SessionBackend::new_session`].
    async fn list_sessions(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        let _ = (state, msg);
        Err(SessionBackendError::Unsupported)
    }

    /// `session/remove`.
    ///
    /// # Errors
    ///
    /// As [`SessionBackend::new_session`].
    async fn remove_session(
        &self,
        state: &mut ServerState<Transport>,
        msg: &Message,
    ) -> Result<(), SessionBackendError> {
        let _ = (state, msg);
        Err(SessionBackendError::Unsupported)
    }

    /// Writes `model` as the session's preference, then makes it the session's
    /// model: the arm-specific half of `handleSetConfigOption`'s `model`
    /// branch, after the model has already been validated.
    ///
    /// # Errors
    ///
    /// Returns [`ModelCommitError`] when the preference did not reach the
    /// store; the session's model is unchanged then.
    async fn commit_model(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        model: &ModelId,
        speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError>;

    /// Writes `effort` as the session's preference, then makes it the
    /// session's effort.
    ///
    /// # Errors
    ///
    /// Returns [`ModelCommitError`] when the preference did not reach the
    /// store; the session's effort is unchanged then.
    async fn commit_effort(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        effort: ReasoningEffort,
    ) -> Result<(), ModelCommitError> {
        let _ = (session, host, effort);
        Err(ModelCommitError::PersistenceUnavailable)
    }

    /// Persists speed choices before publishing them to the live session.
    ///
    /// # Errors
    /// Returns the store failure without changing the session's choices.
    async fn commit_speed(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError> {
        let _ = (session, host, speed);
        Err(ModelCommitError::PersistenceUnavailable)
    }

    /// Writes `provider` and `model` as the session's preferences, then
    /// makes them the session's route: the arm-specific half of
    /// `handleSetConfigOption`'s `provider` branch, after the catalog has
    /// already been validated.
    ///
    /// # Errors
    ///
    /// Returns [`ModelCommitError`] when the preference did not reach the
    /// store; the session's provider and model are unchanged then.
    async fn commit_provider(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        provider: ProviderId,
        model: &ModelId,
        speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError> {
        let _ = (session, host, provider, model, speed);
        Err(ModelCommitError::PersistenceUnavailable)
    }
}

/// An arm that carries no session at all.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoSessionBackend;

#[async_trait(?Send)]
impl<Transport> SessionBackend<Transport> for NoSessionBackend {
    fn unsupported_message(&self) -> &'static str {
        "Method not found"
    }

    async fn commit_model(
        &self,
        session: &ActiveSessionState,
        host: &ServerHost,
        model: &ModelId,
        _speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError> {
        let _ = (session, host, model);
        Err(ModelCommitError::PersistenceUnavailable)
    }
}

#[cfg(test)]
mod tests;
