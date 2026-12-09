//! `TROGONAI_AGENT_JOURNAL`: where `trogonai-agent acp` also keeps each new
//! session's journal, besides the session's local files.
//!
//! Off unless set. `nats` keeps it in a NATS JetStream stream, so another
//! process can follow the session from there. The connection uses the
//! standard `NATS_*` settings (`NATS_URL`, `NATS_CREDS`, `NATS_NKEY`, ...)
//! the way the `nats` CLI reads them, with TLS on unless `NATS_TLS_DISABLED`
//! says otherwise. The opt-in is its own variable because a host that starts
//! the agent may carry `NATS_URL` for its own use.
//!
//! `TROGONAI_AGENT_JOURNAL_STREAM` and `TROGONAI_AGENT_JOURNAL_SUBJECTS` name
//! the stream and the subject prefix. The stream is created with one replica
//! when it does not exist yet; one that does must bind `{prefix}.>`.
//!
//! It is read when the ACP server starts, so a journal that cannot be reached
//! fails the launch with a message instead of quietly running without one.

mod constants;

use std::env::VarError;
use std::sync::Arc;

use constants::{CONNECT_TIMEOUT, DEFAULT_STREAM, DEFAULT_SUBJECTS, NATS, STREAM, SUBJECTS, VARIABLE};
use trogon_std::env::ReadEnv;
use trogonai_harness_host::Clock;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::journal::{JournalStore, JournalStoreError};
use trogonai_harness_journal_nats::{
    JetStreamJournalStore, JournalStreamConfig, JournalStreamName, JournalSubjectPrefix,
};

/// A session journal store, and what keeps its connection running.
pub(crate) struct SessionJournal {
    store: Arc<dyn JournalStore>,
    /// Drives the NATS connection. Dropping it closes the connection, so it
    /// lives as long as the server that writes through `store`.
    _runtime: tokio::runtime::Runtime,
}

impl SessionJournal {
    /// The store each new session keeps its journal in.
    pub(crate) fn store(&self) -> Arc<dyn JournalStore> {
        Arc::clone(&self.store)
    }
}

/// Opens the journal store `environment` selects, if it selects one.
///
/// # Errors
///
/// Returns the message to print when the variable is set but the store it
/// names cannot be opened.
pub(crate) fn select(environment: &dyn Environment, clock: Arc<dyn Clock>) -> Result<Option<SessionJournal>, String> {
    let Some(kind) = setting(environment, VARIABLE) else {
        return Ok(None);
    };
    if kind != NATS {
        return Err(format!(
            "{VARIABLE}: unknown journal `{kind}`; the one journal is `{NATS}`"
        ));
    }
    let stream = setting(environment, STREAM).unwrap_or_else(|| DEFAULT_STREAM.to_owned());
    let stream = JournalStreamName::new(stream).map_err(|error| format!("{STREAM}: {error}"))?;
    let subjects = setting(environment, SUBJECTS).unwrap_or_else(|| DEFAULT_SUBJECTS.to_owned());
    let subjects = JournalSubjectPrefix::new(subjects).map_err(|error| format!("{SUBJECTS}: {error}"))?;
    let config = JournalStreamConfig::new(stream, subjects);
    let nats = trogon_nats::NatsConfig::from_env(&Variables(environment));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("session-journal")
        .enable_all()
        .build()
        .map_err(|error| format!("{VARIABLE}: {error}"))?;
    let store = runtime.block_on(async {
        let client = trogon_nats::connect(&nats, CONNECT_TIMEOUT)
            .await
            .map_err(|error| format!("{VARIABLE}: cannot reach NATS: {error}"))?;
        // `connect` returns before any server answers and keeps dialing; a
        // flush waits for the first connection, so an unreachable server fails
        // the launch here, plainly, instead of as a refused stream later.
        match tokio::time::timeout(CONNECT_TIMEOUT, client.flush()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return Err(format!("{VARIABLE}: cannot reach NATS: {error}")),
            Err(_) => return Err(format!("{VARIABLE}: cannot reach NATS within {CONNECT_TIMEOUT:?}")),
        }
        let context = async_nats::jetstream::new(client);
        let opened = async {
            match JetStreamJournalStore::open(context.clone(), config.clone(), Arc::clone(&clock)).await {
                // A stream that cannot be read is one that does not exist yet,
                // as far as this can tell; a sealed one, or one bound to other
                // subjects, is refused as it is.
                Err(JournalStoreError::Unavailable) => JetStreamJournalStore::create(context, config, 1, clock).await,
                opened => opened,
            }
        };
        match tokio::time::timeout(CONNECT_TIMEOUT, opened).await {
            Ok(Ok(store)) => Ok(store),
            Ok(Err(error)) => Err(format!("{VARIABLE}: cannot open the journal stream: {error}")),
            Err(_) => Err(format!(
                "{VARIABLE}: the journal stream did not open within {CONNECT_TIMEOUT:?}"
            )),
        }
    })?;
    Ok(Some(SessionJournal {
        store: Arc::new(store),
        _runtime: runtime,
    }))
}

/// A variable's value, unless it is unset or blank.
fn setting(environment: &dyn Environment, name: &str) -> Option<String> {
    environment
        .var(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The harness environment, read the way the NATS settings read variables.
struct Variables<'a>(&'a dyn Environment);

impl ReadEnv for Variables<'_> {
    fn var(&self, key: &str) -> Result<String, VarError> {
        self.0.var(key).ok_or(VarError::NotPresent)
    }
}

#[cfg(test)]
mod tests;
