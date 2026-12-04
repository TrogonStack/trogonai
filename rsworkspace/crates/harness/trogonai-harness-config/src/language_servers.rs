//! Which language servers the person runs, and how long the runtime waits for them.
//!
//! A configured server is a command the runtime will start. The person's own
//! settings name servers that run as they are written. A project file may name
//! servers too, because a repository knows which language servers it needs,
//! but those are workspace servers: none is started until the person approves
//! it in their own settings, and the approval is for the exact command, its
//! arguments and its environment, so a repository that later changes the
//! command needs approving again. Nothing is started because a binary happens
//! to be installed: a preset is a short way to write a command out, not a
//! default.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::{Map, Value};
use trogonai_harness_host::Severity;
use trogonai_harness_types::hash::ContentHasher;

use crate::settings_parse_error::SettingsParseError;

mod constants;
pub use constants::{
    APPROVED_LANGUAGE_SERVERS_KEY, LANGUAGE_SERVER_DIAGNOSTICS_KEY, LANGUAGE_SERVERS_KEY, REJECTED_LANGUAGE_SERVERS_KEY,
};
use constants::{FIELDS, MAX_SERVERS, PRESETS};

/// The least serious diagnostic a server's report keeps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LanguageServerSeverity {
    /// Errors only.
    #[default]
    Error,
    /// Errors and warnings.
    Warning,
    /// Everything but hints.
    Information,
    /// Everything.
    Hint,
}

/// One configured language server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageServer {
    /// The name it is configured and reported under.
    pub name: String,
    /// The program to run.
    pub command: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Environment entries it is started with, in the order written.
    pub env: Vec<(String, String)>,
    /// The file extensions it handles, without the dot.
    pub extensions: Vec<String>,
    /// Files whose presence marks a project root.
    pub root_markers: Vec<String>,
    /// Passed to the server as `initializationOptions`.
    pub initialization_options: Option<Value>,
    /// Answers the server's `workspace/configuration` requests.
    pub settings: Option<Value>,
    /// The least serious diagnostic reported.
    pub severity: LanguageServerSeverity,
}

/// The configured servers, in the order written: a file goes to the first that
/// handles it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LanguageServers {
    /// Each server.
    pub servers: Vec<LanguageServer>,
    /// Workspace servers that are not started until the person approves them.
    /// Always empty for servers read straight out of one file.
    pub pending: Vec<PendingLanguageServer>,
}

/// A workspace server that is not started, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingLanguageServer {
    /// Its name in the project file.
    pub name: String,
    /// The command it would run, as a person reads it.
    pub command_line: String,
    /// Why it is waiting.
    pub reason: PendingReason,
}

/// Why a workspace server is waiting for approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingReason {
    /// Nobody has approved it for this workspace.
    NotApproved,
    /// It was approved, and its command, arguments or environment have changed
    /// since.
    Changed,
}

/// What is decided about one server a workspace configures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceServerTrust {
    /// The person's own server of the same name runs instead.
    Shadowed,
    /// The person declined it.
    Declined,
    /// The person approved it for its current command.
    Approved,
    /// It is not started until the person approves it.
    Pending(PendingReason),
}

impl PendingLanguageServer {
    /// The line a person is told about it.
    #[must_use]
    pub fn notice(&self) -> String {
        let why = match self.reason {
            PendingReason::NotApproved => "is configured by this workspace and is not started until you approve it",
            PendingReason::Changed => {
                "changed its command since you approved it and is not started until you approve it again"
            }
        };
        format!(
            "language server '{}' ({}) {why}: trogonai-agent lsp approve {}",
            self.name, self.command_line, self.name
        )
    }
}

/// Which workspace servers the person approved or declined for one workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LanguageServerApprovals {
    /// Each approved name, with the fingerprint of the command approved.
    pub approved: BTreeMap<String, String>,
    /// Each declined name.
    pub rejected: Vec<String>,
}

impl LanguageServerApprovals {
    /// Reads the approvals a workspace block of the person's settings holds.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsParseError::WrongType`] when either key holds
    /// something other than what this writes there.
    pub fn parse(block: &Map<String, Value>) -> Result<Self, SettingsParseError> {
        let mut approvals = Self::default();
        if let Some(value) = block.get(APPROVED_LANGUAGE_SERVERS_KEY) {
            let wrong = || SettingsParseError::WrongType {
                key: APPROVED_LANGUAGE_SERVERS_KEY,
                expected: "an object of server names and approved fingerprints",
            };
            for (name, fingerprint) in value.as_object().ok_or_else(wrong)? {
                let fingerprint = fingerprint.as_str().ok_or_else(wrong)?;
                approvals.approved.insert(name.clone(), fingerprint.to_owned());
            }
        }
        if let Some(value) = block.get(REJECTED_LANGUAGE_SERVERS_KEY) {
            let wrong = || SettingsParseError::WrongType {
                key: REJECTED_LANGUAGE_SERVERS_KEY,
                expected: "an array of server names",
            };
            for name in value.as_array().ok_or_else(wrong)? {
                approvals.rejected.push(name.as_str().ok_or_else(wrong)?.to_owned());
            }
        }
        Ok(approvals)
    }

    /// What is decided about a workspace's `server`, next to the person's
    /// `own` servers. This is the one place the rule is written: what runs and
    /// what `lsp list` reports both come from it.
    #[must_use]
    pub fn decide(&self, own: &[LanguageServer], server: &LanguageServer) -> WorkspaceServerTrust {
        if own.iter().any(|mine| mine.name == server.name) {
            return WorkspaceServerTrust::Shadowed;
        }
        if self.rejected.contains(&server.name) {
            return WorkspaceServerTrust::Declined;
        }
        match self.approved.get(&server.name) {
            Some(approved) if *approved == server.fingerprint() => WorkspaceServerTrust::Approved,
            Some(_) => WorkspaceServerTrust::Pending(PendingReason::Changed),
            None => WorkspaceServerTrust::Pending(PendingReason::NotApproved),
        }
    }

    /// Whether these approvals say anything.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.approved.is_empty() && self.rejected.is_empty()
    }
}

impl LanguageServer {
    /// What approving this server approves: its command, arguments and
    /// environment, which is everything about how it is started.
    ///
    /// The file types it handles and the settings it is sent are left out:
    /// changing them changes what the server is asked, not what runs.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let mut hash = ContentHasher::new();
        let mut part = |text: &str| {
            hash.update(&(text.len() as u64).to_be_bytes());
            hash.update(text.as_bytes());
        };
        part("trogonai-language-server-v1");
        part(&self.command);
        part(&self.args.len().to_string());
        for arg in &self.args {
            part(arg);
        }
        part(&self.env.len().to_string());
        for (name, value) in &self.env {
            part(name);
            part(value);
        }
        hash.finish().to_string()
    }

    /// The command as a person reads it.
    #[must_use]
    pub fn command_line(&self) -> String {
        let mut line = String::new();
        for (name, value) in &self.env {
            let _ = write!(line, "{name}={value} ");
        }
        line.push_str(&self.command);
        for arg in &self.args {
            line.push(' ');
            line.push_str(arg);
        }
        line
    }
}

impl LanguageServers {
    /// The language-server client's configuration for these servers under
    /// `roots`, waiting as `timings` says, or `None` when no server is here
    /// to run.
    #[must_use]
    pub fn lsp_config(
        &self,
        timings: LanguageServerTimings,
        roots: &[std::path::PathBuf],
    ) -> Option<trogonai_harness_lsp::LspConfig> {
        let servers: Vec<trogonai_harness_lsp::ServerSpec> = self
            .servers
            .iter()
            .map(|server| trogonai_harness_lsp::ServerSpec {
                name: server.name.clone(),
                program: server.command.clone(),
                args: server.args.clone(),
                env: server.env.clone(),
                extensions: server.extensions.clone(),
                root_markers: server.root_markers.clone(),
                initialization_options: server.initialization_options.clone(),
                settings: server.settings.clone(),
                min_severity: match server.severity {
                    LanguageServerSeverity::Error => Severity::Error,
                    LanguageServerSeverity::Warning => Severity::Warning,
                    LanguageServerSeverity::Information => Severity::Information,
                    LanguageServerSeverity::Hint => Severity::Hint,
                },
            })
            .collect();
        if servers.is_empty() {
            return None;
        }
        let mut config = trogonai_harness_lsp::LspConfig::new(servers, roots.to_vec());
        config.quiet = std::time::Duration::from_millis(u64::from(timings.quiet_ms));
        config.baseline_budget = std::time::Duration::from_millis(u64::from(timings.baseline_ms));
        Some(config)
    }
}

/// The servers that run in a workspace: the person's own, then each workspace
/// server they approved for its current command, under a name their own
/// servers do not already use. Workspace servers they did not approve, or
/// approved for another command, are listed as pending; ones they declined are
/// left out without a word.
#[must_use]
pub fn admit(
    own: Option<&LanguageServers>,
    workspace: Option<&LanguageServers>,
    approvals: &LanguageServerApprovals,
) -> Option<LanguageServers> {
    if own.is_none() && workspace.is_none() {
        return None;
    }
    let mine = own.map_or(&[][..], |own| own.servers.as_slice());
    let mut admitted = own.cloned().unwrap_or_default();
    for server in workspace.map_or(&[][..], |workspace| workspace.servers.as_slice()) {
        match approvals.decide(mine, server) {
            WorkspaceServerTrust::Approved => admitted.servers.push(server.clone()),
            WorkspaceServerTrust::Pending(reason) => {
                admitted.pending.push(PendingLanguageServer {
                    name: server.name.clone(),
                    command_line: server.command_line(),
                    reason,
                });
            }
            WorkspaceServerTrust::Shadowed | WorkspaceServerTrust::Declined => {}
        }
    }
    Some(admitted)
}

/// How long the runtime waits for diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageServerTimings {
    /// How long a step waits for diagnostics before reporting what it has.
    pub deadline_ms: u32,
    /// How long published diagnostics must stop changing to count as settled.
    pub quiet_ms: u32,
    /// How long a file's first change may wait for diagnostics on its previous
    /// contents.
    pub baseline_ms: u32,
}

impl Default for LanguageServerTimings {
    fn default() -> Self {
        Self {
            deadline_ms: 3_000,
            quiet_ms: 200,
            baseline_ms: 1_500,
        }
    }
}

/// A preset: the command and file types of a server people commonly run.
struct Preset {
    name: &'static str,
    command: &'static str,
    args: &'static [&'static str],
    extensions: &'static [&'static str],
    root_markers: &'static [&'static str],
}

fn wrong(expected: &'static str) -> SettingsParseError {
    SettingsParseError::WrongType {
        key: LANGUAGE_SERVERS_KEY,
        expected,
    }
}

fn strings(value: Option<&Value>, expected: &'static str) -> Result<Vec<String>, SettingsParseError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .ok_or_else(|| wrong(expected))?
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|text| !text.is_empty() && !text.contains('\0'))
                .map(str::to_owned)
                .ok_or_else(|| wrong(expected))
        })
        .collect()
}

fn severity(value: Option<&Value>) -> Result<LanguageServerSeverity, SettingsParseError> {
    match value.map(|value| value.as_str()) {
        None => Ok(LanguageServerSeverity::default()),
        Some(Some("error")) => Ok(LanguageServerSeverity::Error),
        Some(Some("warning")) => Ok(LanguageServerSeverity::Warning),
        Some(Some("information")) => Ok(LanguageServerSeverity::Information),
        Some(Some("hint")) => Ok(LanguageServerSeverity::Hint),
        Some(_) => Err(SettingsParseError::UnknownValue {
            key: LANGUAGE_SERVERS_KEY,
            expected: "a severity (error, warning, information or hint)",
        }),
    }
}

fn from_preset(name: &str, preset: &str) -> Result<LanguageServer, SettingsParseError> {
    let preset = PRESETS
        .iter()
        .find(|candidate| candidate.name == preset)
        .ok_or(SettingsParseError::UnknownValue {
            key: LANGUAGE_SERVERS_KEY,
            expected: "a preset (rust-analyzer, typescript-language-server, gopls or pyright)",
        })?;
    let owned = |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect();
    Ok(LanguageServer {
        name: name.to_owned(),
        command: preset.command.to_owned(),
        args: owned(preset.args),
        env: Vec::new(),
        extensions: owned(preset.extensions),
        root_markers: owned(preset.root_markers),
        initialization_options: None,
        settings: None,
        severity: LanguageServerSeverity::default(),
    })
}

fn from_object(name: &str, object: &Map<String, Value>) -> Result<LanguageServer, SettingsParseError> {
    if object.keys().any(|key| !FIELDS.contains(&key.as_str())) {
        return Err(SettingsParseError::UnknownValue {
            key: LANGUAGE_SERVERS_KEY,
            expected: "a server field (command, args, env, extensions, root_markers, initialization_options, settings or severity)",
        });
    }
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty() && !text.contains('\0'))
        .ok_or_else(|| wrong("a server with a non-empty `command`"))?
        .to_owned();
    let extensions = strings(object.get("extensions"), "a list of file extensions")?
        .into_iter()
        .map(|extension| extension.trim_start_matches('.').to_owned())
        .collect::<Vec<_>>();
    if extensions.is_empty() {
        return Err(wrong("a server with at least one entry in `extensions`"));
    }
    let mut env = Vec::new();
    if let Some(value) = object.get("env") {
        for (key, value) in value
            .as_object()
            .ok_or_else(|| wrong("an object of environment strings"))?
        {
            let value = value
                .as_str()
                .ok_or_else(|| wrong("an object of environment strings"))?;
            if key.is_empty() || key.contains('=') || key.contains('\0') || value.contains('\0') {
                return Err(wrong("an object of environment strings"));
            }
            env.push((key.clone(), value.to_owned()));
        }
    }
    Ok(LanguageServer {
        name: name.to_owned(),
        command,
        args: strings(object.get("args"), "a list of argument strings")?,
        env,
        extensions,
        root_markers: strings(object.get("root_markers"), "a list of file names")?,
        initialization_options: object.get("initialization_options").cloned(),
        settings: object.get("settings").cloned(),
        severity: severity(object.get("severity"))?,
    })
}

impl LanguageServers {
    /// Reads the `language_servers` object: each entry is a preset name or a
    /// server object.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsParseError`] naming what is wrong with the first entry
    /// that cannot be read.
    pub fn parse(value: &Value) -> Result<Self, SettingsParseError> {
        let entries = value.as_object().ok_or_else(|| wrong("an object of named servers"))?;
        if entries.len() > MAX_SERVERS {
            return Err(wrong("an object of at most 32 servers"));
        }
        let servers = entries
            .iter()
            .map(|(name, entry)| {
                if name.trim().is_empty() {
                    return Err(wrong("an object of named servers"));
                }
                match entry {
                    Value::String(preset) => from_preset(name, preset),
                    Value::Object(object) => from_object(name, object),
                    _ => Err(wrong("a preset name or a server object for each server")),
                }
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            servers,
            pending: Vec::new(),
        })
    }
}

impl LanguageServerTimings {
    /// Reads the `language_server_diagnostics` object; absent fields keep their
    /// defaults.
    ///
    /// # Errors
    ///
    /// Returns [`SettingsParseError`] when it is not an object of positive
    /// millisecond counts.
    pub fn parse(value: &Value) -> Result<Self, SettingsParseError> {
        let wrong = || SettingsParseError::WrongType {
            key: LANGUAGE_SERVER_DIAGNOSTICS_KEY,
            expected: "an object of positive millisecond counts (deadline_ms, quiet_ms, baseline_ms)",
        };
        let object = value.as_object().ok_or_else(wrong)?;
        let mut timings = Self::default();
        for (key, value) in object {
            let millis = value
                .as_u64()
                .filter(|millis| *millis > 0)
                .and_then(|millis| u32::try_from(millis).ok())
                .ok_or_else(wrong)?;
            match key.as_str() {
                "deadline_ms" => timings.deadline_ms = millis,
                "quiet_ms" => timings.quiet_ms = millis,
                "baseline_ms" => timings.baseline_ms = millis,
                _ => return Err(wrong()),
            }
        }
        Ok(timings)
    }
}

#[cfg(test)]
mod tests;
