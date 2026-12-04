//! Module constants.

pub(super) const WRITER_LOCK_POISONED: &str = "shared writer lock poisoned by a panicking holder";

/// What `initialize` reports as the runtime's own version: `agentInfo.version`.
pub(super) const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// What a client is told when a configured provider has no key to send.
pub(super) const MISSING_CONFIGURED_CREDENTIAL_MESSAGE: &str =
    "No credential for the selected provider. Set the variable it names or run `setup <provider>`.";
