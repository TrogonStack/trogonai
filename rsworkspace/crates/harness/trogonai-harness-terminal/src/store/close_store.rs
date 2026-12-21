//! Writing a session's close transaction down, reading it back, and
//! clearing it.
//!
//! `write_close_transaction` checks its rendered size against
//! [`super::MAX_EVENT_BYTES`], so it earns its own
//! [`CloseTransactionTooLargeError`].

use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_types::SessionId;

use super::naming::close_transaction_name;
use super::{CloseTransaction, InvalidCloseTransactionError, MAX_EVENT_BYTES};

/// A close transaction that renders larger than a store may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a close transaction renders larger than a store may hold")]
pub struct CloseTransactionTooLargeError;

/// The name [`CloseTransactionTooLargeError`] had before every error type ended in `Error`.
pub type CloseTransactionTooLarge = CloseTransactionTooLargeError;

/// Why a close transaction could not be written.
#[derive(Debug, thiserror::Error)]
pub enum WriteCloseTransactionError {
    /// The transaction's own schema, clock or events do not hold up.
    #[error(transparent)]
    Invalid(#[from] InvalidCloseTransactionError),
    /// The transaction is well-formed, but renders larger than a store may
    /// hold.
    #[error(transparent)]
    TooLarge(#[from] CloseTransactionTooLargeError),
    /// The capability could not put the bytes in place.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
}

/// Puts `transaction` down as `session_id`'s in-flight close transaction,
/// replacing whatever was there.
///
/// # Errors
///
/// See [`WriteCloseTransactionError`].
pub(crate) async fn write_close_transaction(
    capability: &mut SessionChildCapability,
    session_id: &SessionId,
    transaction: &CloseTransaction,
) -> Result<(), WriteCloseTransactionError> {
    transaction.validate()?;
    #[expect(clippy::expect_used, reason = "a close transaction writes down")]
    let bytes = serde_json::to_vec(transaction).expect("a close transaction writes down");
    if bytes.len() > MAX_EVENT_BYTES {
        return Err(CloseTransactionTooLargeError.into());
    }
    let name = ManagedName::new(close_transaction_name(session_id))?;
    capability
        .atomic_replace(ManagedChildKind::TerminalState, &name, &bytes)
        .await?;
    Ok(())
}

/// Why a close transaction could not be loaded, once one is known to be
/// filed.
#[derive(Debug, thiserror::Error)]
pub enum LoadCloseTransactionError {
    /// What was read back does not hang together as a close transaction.
    #[error("that close transaction does not hang together")]
    Invalid,
    /// The capability could not reach the transaction's bytes.
    #[error(transparent)]
    Store(#[from] ChildStoreError),
}

/// Reads back `session_id`'s in-flight close transaction, if it has one.
///
/// # Errors
///
/// See [`LoadCloseTransactionError`]. No transaction being in flight is not
/// an error: it is this function's own `Ok(None)`.
pub(crate) async fn load_close_transaction(
    capability: &mut SessionChildCapability,
    session_id: &SessionId,
) -> Result<Option<CloseTransaction>, LoadCloseTransactionError> {
    let name = ManagedName::new(close_transaction_name(session_id))?;
    let file = match capability
        .open_file_read_only(ManagedChildKind::TerminalState, &name)
        .await
    {
        Ok(file) => file,
        Err(ChildStoreError::NotFound) => return Ok(None),
        Err(other) => return Err(other.into()),
    };
    let bytes = file.read_to_end(MAX_EVENT_BYTES).await?;
    let transaction: CloseTransaction =
        serde_json::from_slice(&bytes).map_err(|_| LoadCloseTransactionError::Invalid)?;
    transaction.validate().map_err(|_| LoadCloseTransactionError::Invalid)?;
    Ok(Some(transaction))
}

/// Clears `session_id`'s in-flight close transaction, if it has one.
///
/// # Errors
///
/// Returns [`ChildStoreError`] for a capability failure other than the
/// transaction already being absent, which this treats as success.
pub(crate) async fn delete_close_transaction(
    capability: &mut SessionChildCapability,
    session_id: &SessionId,
) -> Result<(), ChildStoreError> {
    let name = ManagedName::new(close_transaction_name(session_id))?;
    match capability.delete(ManagedChildKind::TerminalState, &name).await {
        Ok(()) | Err(ChildStoreError::NotFound) => Ok(()),
        Err(other) => Err(other),
    }
}

#[cfg(test)]
mod tests;
