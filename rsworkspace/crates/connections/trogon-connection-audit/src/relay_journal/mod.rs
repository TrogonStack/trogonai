//! Shared Decider state and protected storage for the relay invocation receipt.

mod acknowledgement;
mod commands;
mod event;
mod key;
mod restore;
mod retention;
mod state;
mod store;

pub use acknowledgement::RelayAuditAcknowledgement;
pub use commands::{
    ClaimInvocation, FenceOwner, RecordAcceptance, RecordSendIntent, RecordTerminal, RelayCommandError,
};
pub use event::TERMINAL as RELAY_TERMINAL_EVENT_TYPE;
pub use event::{RelayInvocationEvent, Terminal as RelayTerminal};
pub use key::{AUDIT_EVENT_NAMESPACE, RelayAuditEvent, RelayInvocationKey, RelayInvocationKeyError};
pub use restore::{RESTORE_FENCE_BUCKET, RESTORE_FENCE_KEY, RestoreFence, RestoreFenceError};
pub use retention::{NONCE_RETENTION_SAFETY_MARGIN, NoncePruneRefusal, NonceRetention, NonceRetentionError};
pub use state::{
    RelayCompletion, RelayCompletionDetails, RelayEvolveError, RelayInvocationState, RelayInvocationTerminalReason,
    RelayPhase,
};
pub use store::{
    DeciderJournal, JetStreamRelayJournal, JournalError, RelayJournal, RelayJournalError, RelaySubjects,
    jetstream_journal, protected_relay_stream_config, provision_jetstream_journal,
};
