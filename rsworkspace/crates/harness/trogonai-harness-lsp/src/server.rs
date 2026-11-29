//! One configured server for one root: starting it, keeping it told about
//! documents, restarting it when it dies, and asking it for diagnostics.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::process::Command;
use trogonai_harness_host::{CancelToken, Diagnostic, ProcessAttach, Unavailable};
use trogonai_harness_jsonrpc::{Deadline, Seams};

use crate::config::ServerSpec;
use crate::connection::{Connection, LspError};
use crate::position::to_position;
use crate::protocol::{
    Capabilities, FileEvent, PullReport, Save, WireDiagnostic, did_change, did_change_watched_files, did_close,
    did_open, did_save, document_diagnostic, empty_object, initialize_params, parse_pull_report,
};

mod constants;
use constants::{CONTENT_MODIFIED, RESTART_LIMIT, SERVER_CANCELLED, STABLE_AFTER};

/// What the client needs from the host to drive a server.
#[derive(Clone, Copy)]
pub(crate) struct Env<'call> {
    pub attach: &'call dyn ProcessAttach,
    pub seams: Seams<'call>,
    pub max_frame_bytes: usize,
    pub quiet: Duration,
}

/// A document the server has been told about.
#[derive(Debug)]
pub(crate) struct Doc {
    pub version: i64,
    pub text: String,
    language_id: String,
    /// The connection's arrival count when this version was sent, so an
    /// unversioned publication can be told apart from one about older text.
    synced_arrival: u64,
    last_pull: Option<Vec<WireDiagnostic>>,
}

enum Phase {
    Idle,
    Initializing {
        connection: Connection,
        request: u64,
    },
    Running {
        connection: Connection,
        capabilities: Capabilities,
    },
    Backoff {
        until: Deadline,
    },
    Failed,
}

/// What asking for a document's diagnostics came to.
pub(crate) enum Collected {
    /// Diagnostics that describe the text the server was last sent.
    Fresh(Vec<WireDiagnostic>),
    /// Nothing that can be shown to describe that text arrived in time.
    Pending,
}

pub(crate) struct Server {
    pub spec: Arc<ServerSpec>,
    pub root: PathBuf,
    root_uri: String,
    phase: Phase,
    failures: u32,
    started_at: Option<Duration>,
    docs: BTreeMap<String, Doc>,
}

impl Server {
    pub fn new(spec: Arc<ServerSpec>, root: PathBuf, root_uri: String) -> Self {
        Self {
            spec,
            root,
            root_uri,
            phase: Phase::Idle,
            failures: 0,
            started_at: None,
            docs: BTreeMap::new(),
        }
    }

    pub fn doc(&self, uri: &str) -> Option<&Doc> {
        self.docs.get(uri)
    }

    /// Brings the server to where it can be asked something, as far as
    /// `deadline` allows.
    ///
    /// A slow start is not a failure: the `initialize` request stays
    /// outstanding and the next call carries on waiting for it.
    pub async fn ready(&mut self, env: Env<'_>, deadline: Deadline, cancel: &CancelToken) -> Result<(), Unavailable> {
        loop {
            match &mut self.phase {
                Phase::Failed => return Err(Unavailable::ServerFailed),
                Phase::Backoff { until } => {
                    if !until.expired(env.seams.clock) {
                        return Err(Unavailable::Starting);
                    }
                    self.phase = Phase::Idle;
                }
                Phase::Idle => {
                    let started = Connection::start(
                        env.attach,
                        self.command(),
                        self.spec.settings.clone(),
                        env.max_frame_bytes,
                    )
                    .await;
                    let mut connection = match started {
                        Ok(connection) => connection,
                        Err(_) => {
                            self.fail(env).await;
                            continue;
                        }
                    };
                    let params = initialize_params(
                        &self.root_uri,
                        &self.root_name(),
                        self.spec.initialization_options.as_ref(),
                    );
                    match connection.begin(env.seams, "initialize", &params, cancel).await {
                        Ok(request) => {
                            self.started_at = Some(env.seams.clock.elapsed());
                            self.phase = Phase::Initializing { connection, request };
                        }
                        Err(_) => {
                            self.phase = Phase::Initializing {
                                connection,
                                request: u64::MAX,
                            };
                            self.fail(env).await;
                        }
                    }
                }
                Phase::Initializing { connection, request } => {
                    let request = *request;
                    let waited = connection
                        .pump_until(env.seams, deadline, cancel, |connection| connection.has_answer(request))
                        .await;
                    match waited {
                        Err(LspError::TimedOut | LspError::Cancelled) => {
                            return Err(Unavailable::Starting);
                        }
                        Err(_) => {
                            self.fail(env).await;
                            continue;
                        }
                        Ok(()) => {}
                    }
                    let Some(Ok(result)) = connection.take_answer(request) else {
                        self.fail(env).await;
                        continue;
                    };
                    let capabilities = Capabilities::from_initialize_result(&result);
                    if connection
                        .notify(env.seams, "initialized", &empty_object())
                        .await
                        .is_err()
                    {
                        self.fail(env).await;
                        continue;
                    }
                    let Phase::Initializing { connection, .. } = std::mem::replace(&mut self.phase, Phase::Idle) else {
                        unreachable!("the phase was matched as initializing above");
                    };
                    self.phase = Phase::Running {
                        connection,
                        capabilities,
                    };
                    self.reopen_documents(env).await;
                }
                Phase::Running { connection, .. } => {
                    if connection.is_running() && connection.drain_ready(env.seams).await.is_ok() {
                        return Ok(());
                    }
                    self.fail(env).await;
                }
            }
        }
    }

    /// Records the document's new text and, when the server is up, tells it.
    pub async fn sync(&mut self, env: Env<'_>, uri: &str, language_id: &str, text: String) {
        let version = self.docs.get(uri).map_or(1, |doc| doc.version + 1);
        let opened = !self.docs.contains_key(uri);
        let arrival = self.running().map_or(0, |(connection, _)| connection.arrivals());
        self.docs.insert(
            uri.to_owned(),
            Doc {
                version,
                text,
                language_id: language_id.to_owned(),
                synced_arrival: arrival,
                last_pull: None,
            },
        );
        let Some(doc) = self.docs.get(uri) else {
            return;
        };
        let Some((connection, capabilities)) = running_mut(&mut self.phase) else {
            return;
        };
        let sent = if opened {
            connection
                .notify(
                    env.seams,
                    "textDocument/didOpen",
                    &did_open(uri, &doc.language_id, doc.version, &doc.text),
                )
                .await
        } else {
            connection
                .notify(
                    env.seams,
                    "textDocument/didChange",
                    &did_change(uri, doc.version, &doc.text),
                )
                .await
        };
        if sent.is_err() {
            return;
        }
        let saved = match capabilities.save {
            Save::Never => return,
            Save::Notify => did_save(uri, None),
            Save::WithText => did_save(uri, Some(&doc.text)),
        };
        let _ = connection.notify(env.seams, "textDocument/didSave", &saved).await;
    }

    /// Forgets the document and tells the server it is closed.
    pub async fn close(&mut self, env: Env<'_>, uri: &str) {
        if self.docs.remove(uri).is_none() {
            return;
        }
        if let Some((connection, _)) = running_mut(&mut self.phase) {
            let _ = connection
                .notify(env.seams, "textDocument/didClose", &did_close(uri))
                .await;
        }
    }

    /// Tells the server a file appeared or disappeared on disk.
    pub async fn watched(&mut self, env: Env<'_>, uri: &str, event: FileEvent) {
        if let Some((connection, _)) = running_mut(&mut self.phase) {
            let _ = connection
                .notify(
                    env.seams,
                    "workspace/didChangeWatchedFiles",
                    &did_change_watched_files(uri, event),
                )
                .await;
        }
    }

    /// The server's diagnostics for the version of `uri` it was last sent.
    pub async fn collect(&mut self, env: Env<'_>, uri: &str, deadline: Deadline, cancel: &CancelToken) -> Collected {
        let Some((version, synced_arrival)) = self.docs.get(uri).map(|doc| (doc.version, doc.synced_arrival)) else {
            return Collected::Pending;
        };
        let Some((connection, capabilities)) = running_mut(&mut self.phase) else {
            return Collected::Pending;
        };
        if capabilities.pull_diagnostics {
            let answer = connection
                .request(
                    env.seams,
                    "textDocument/diagnostic",
                    &document_diagnostic(uri),
                    deadline,
                    cancel,
                )
                .await;
            let report = match answer {
                Ok(result) => parse_pull_report(&result),
                Err(LspError::Rpc { code, .. }) if code == CONTENT_MODIFIED || code == SERVER_CANCELLED => {
                    return Collected::Pending;
                }
                Err(_) => return Collected::Pending,
            };
            let doc = self.docs.get_mut(uri);
            return match (report, doc) {
                (Some(PullReport::Full(items)), Some(doc)) => {
                    doc.last_pull = Some(items.clone());
                    Collected::Fresh(items)
                }
                (Some(PullReport::Unchanged), Some(doc)) => {
                    doc.last_pull.clone().map_or(Collected::Pending, Collected::Fresh)
                }
                _ => Collected::Pending,
            };
        }

        // A pushed report describes this text only if it names this version or
        // a later one; an unversioned one only if it arrived after the text was
        // sent. Anything else is about text the server no longer has.
        let describes_this_text = |connection: &Connection| {
            connection.publication(uri).is_some_and(|publication| {
                publication
                    .version
                    .map_or(publication.arrival > synced_arrival, |published| published >= version)
            })
        };
        if connection
            .pump_until(env.seams, deadline, cancel, describes_this_text)
            .await
            .is_err()
        {
            return Collected::Pending;
        }
        // Servers often publish twice for one change, a quick pass and then a
        // slower one; the answer is whatever is there once publishing stops.
        loop {
            let seen = connection.publication(uri).map_or(0, |publication| publication.arrival);
            let quiet = Deadline::earlier_of(Some(deadline), Deadline::after(env.seams.clock, env.quiet));
            let changed = connection
                .pump_until(env.seams, quiet, cancel, |connection| {
                    connection
                        .publication(uri)
                        .is_some_and(|publication| publication.arrival != seen)
                })
                .await;
            match changed {
                Ok(()) => {}
                Err(LspError::TimedOut) => break,
                Err(_) => return Collected::Pending,
            }
        }
        match connection.publication(uri) {
            Some(publication) if describes_this_text(connection) => Collected::Fresh(publication.diagnostics.clone()),
            _ => Collected::Pending,
        }
    }

    /// What the server said it can do, once it is running.
    pub fn capabilities(&self) -> Option<Capabilities> {
        self.running().map(|(_, capabilities)| capabilities)
    }

    /// Sends a request to the running server and waits for its answer.
    pub async fn ask(
        &mut self,
        env: Env<'_>,
        method: &str,
        params: &serde_json::Value,
        deadline: Deadline,
        cancel: &CancelToken,
    ) -> Result<serde_json::Value, LspError> {
        let Some((connection, _)) = running_mut(&mut self.phase) else {
            return Err(LspError::ConnectionClosed);
        };
        connection.request(env.seams, method, params, deadline, cancel).await
    }

    /// Places the server's diagnostics in the text they describe.
    pub fn place(&self, uri: &str, wire: &[WireDiagnostic]) -> Vec<Diagnostic> {
        let Some(doc) = self.docs.get(uri) else {
            return Vec::new();
        };
        let encoding = self
            .running()
            .map_or_else(Default::default, |(_, capabilities)| capabilities.encoding);
        wire.iter()
            .filter(|diagnostic| diagnostic.severity <= self.spec.min_severity)
            .map(|diagnostic| Diagnostic {
                severity: diagnostic.severity,
                start: to_position(&doc.text, diagnostic.start, encoding),
                end: to_position(&doc.text, diagnostic.end, encoding),
                code: diagnostic.code.clone(),
                source: diagnostic.source.clone(),
                message: diagnostic.message.clone(),
            })
            .collect()
    }

    pub async fn shutdown(&mut self, env: Env<'_>) {
        match std::mem::replace(&mut self.phase, Phase::Failed) {
            Phase::Initializing { mut connection, .. } | Phase::Running { mut connection, .. } => {
                connection.shutdown(env.seams).await;
            }
            Phase::Idle | Phase::Backoff { .. } | Phase::Failed => {}
        }
    }

    fn running(&self) -> Option<(&Connection, Capabilities)> {
        match &self.phase {
            Phase::Running {
                connection,
                capabilities,
            } => Some((connection, *capabilities)),
            _ => None,
        }
    }

    async fn reopen_documents(&mut self, env: Env<'_>) {
        let Some((connection, _)) = running_mut(&mut self.phase) else {
            return;
        };
        let arrival = connection.arrivals();
        for (uri, doc) in &mut self.docs {
            doc.synced_arrival = arrival;
            doc.last_pull = None;
            let _ = connection
                .notify(
                    env.seams,
                    "textDocument/didOpen",
                    &did_open(uri, &doc.language_id, doc.version, &doc.text),
                )
                .await;
        }
    }

    /// Takes a broken server down and decides whether it gets another try.
    ///
    /// A server that ran a while before failing is not in a crash loop, so its
    /// count starts over; one that keeps failing at once is given up on.
    async fn fail(&mut self, env: Env<'_>) {
        if let Phase::Initializing { mut connection, .. } | Phase::Running { mut connection, .. } =
            std::mem::replace(&mut self.phase, Phase::Idle)
        {
            connection.shutdown(env.seams).await;
        }
        let now = env.seams.clock.elapsed();
        let stable = self
            .started_at
            .is_some_and(|started| now.saturating_sub(started) >= STABLE_AFTER);
        self.failures = if stable { 1 } else { self.failures + 1 };
        self.started_at = None;
        self.phase = if self.failures > RESTART_LIMIT {
            Phase::Failed
        } else {
            Phase::Backoff {
                until: Deadline::after(env.seams.clock, restart_delay(self.failures)),
            }
        };
    }

    fn command(&self) -> Command {
        let mut command = Command::new(self.spec.program.clone()).current_dir(self.root.clone());
        for arg in &self.spec.args {
            command = command.arg(arg.clone());
        }
        for (name, value) in &self.spec.env {
            command.env.insert(name.clone(), value.clone());
        }
        command
    }

    fn root_name(&self) -> String {
        self.root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("workspace")
            .to_owned()
    }
}

fn running_mut(phase: &mut Phase) -> Option<(&mut Connection, Capabilities)> {
    match phase {
        Phase::Running {
            connection,
            capabilities,
        } => Some((connection, *capabilities)),
        _ => None,
    }
}

/// One second after the first failure, doubling, at most thirty.
fn restart_delay(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(5);
    Duration::from_secs(1u64 << doublings).min(Duration::from_secs(30))
}

#[cfg(test)]
mod tests;
