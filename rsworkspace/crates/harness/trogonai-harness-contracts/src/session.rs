//! The session-persistence contract.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use trogonai_harness_types::{Message, ModelId, SessionId};

/// A failed session-store operation.
#[derive(Debug, thiserror::Error)]
pub enum SessionStoreError {
    /// No session with that id.
    #[error("unknown session: {0}")]
    NotFound(SessionId),
    /// The stored bytes did not decode.
    #[error("session {id} is corrupt: {message}")]
    Corrupt {
        /// Session involved.
        id: SessionId,
        /// Detail.
        message: String,
    },
    /// The backing store failed.
    #[error("session store unavailable: {0}")]
    Unavailable(String),
}

/// A persisted conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    /// Identity.
    pub id: SessionId,
    /// Model the session last used.
    pub model: ModelId,
    /// Full transcript.
    pub messages: Vec<Message>,
    /// Unix milliseconds the session was created.
    pub created_at_ms: i64,
    /// Unix milliseconds of the last write.
    pub updated_at_ms: i64,
}

/// Where sessions are kept.
#[async_trait]
pub trait SessionStore: Send + Sync {
    /// Loads a session.
    async fn load(&self, id: &SessionId) -> Result<SessionRecord, SessionStoreError>;

    /// Writes a session, creating or replacing it.
    ///
    /// Implementations must be idempotent: saving the same record twice leaves the
    /// same state, so a retried turn cannot duplicate a transcript.
    async fn save(&self, record: &SessionRecord) -> Result<(), SessionStoreError>;

    /// Lists known session ids, most recently updated first.
    async fn list(&self) -> Result<Vec<SessionId>, SessionStoreError>;

    /// Deletes a session. Deleting an absent session succeeds.
    async fn delete(&self, id: &SessionId) -> Result<(), SessionStoreError>;
}
