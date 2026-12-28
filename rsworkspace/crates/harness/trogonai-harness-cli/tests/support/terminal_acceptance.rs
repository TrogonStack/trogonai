//! Included by `#[path]` into more than one test binary, each of which only
//! exercises the subset of this toolkit its own scenarios need; unused-item
//! warnings are therefore per-binary noise, not a sign of actual dead code.
#![allow(dead_code)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
#[cfg(target_os = "macos")]
use trogonai_harness_host::CurrentProcess;
use trogonai_harness_host::process::Command;

#[path = "private_modes.rs"]
pub mod private_modes;

pub const ARGS_ENV: &str = "TROGONAI_AGENT_RELEASE_PTY_ACCEPTANCE_ARGS";
/// How long the fixture waits for a connection that has not started a request before treating it as idle.
const IDLE_TIMEOUT: Duration = Duration::from_secs(2);
/// Ends a hung fixture test instead of leaving it to run forever. It proves nothing about speed, so it is far
/// longer than any delay a loaded machine adds; what a test claims must come from its own assertions.
const HANG_GUARD: Duration = Duration::from_secs(120);
static PROFILE_ORDINAL: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_os = "macos")]
pub fn sandbox_policy(home: &Path) -> String {
    let uid = trogonai_harness_host_native::current_process::NativeCurrentProcess
        .user()
        .expect("native user");
    let endpoint = trogonai_harness_terminal::host::resolve_endpoint_selection(
        trogonai_harness_host::OperatingSystem::MacOs,
        home,
        uid.get(),
    )
    .expect("the isolated terminal endpoint is supported")
    .endpoint_path;
    let endpoint = serde_json::to_string(&endpoint.to_string_lossy()).expect("endpoint path is text");
    // macOS refuses its setuid identity inspector inside an inherited sandbox.
    format!(
        "(version 1) (allow default) (deny network-outbound) (allow network-outbound (remote ip \"localhost:*\")) (allow network-outbound (remote unix-socket (path-literal {endpoint}))) (allow process-exec (literal \"/bin/ps\") (with no-sandbox))"
    )
}

pub fn isolated_command(args_json: &str) -> Command {
    isolated_command_with_fixture_policy(args_json, None)
}

/// Uses only a policy explicitly carried by the fixture's env-cleared driver.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
pub fn isolated_command_with_fixture_policy(args_json: &str, fixture_policy: Option<&str>) -> Command {
    let args: Vec<String> = serde_json::from_str(args_json).expect("the driver supplies CLI args");
    let mut environment = BTreeMap::new();
    for name in [
        "HOME",
        "PATH",
        "SHELL",
        "TERM",
        "NO_PROXY",
        "TROGONAI_AGENT_DISABLE_KEYCHAIN",
        "TROGONAI_AGENT_AUTO_UPGRADE",
    ] {
        environment.insert(name.into(), std::env::var(name).expect("isolated variable"));
    }
    for name in [
        "NO_COLOR",
        "TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_POINT",
        "TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_CORRELATION",
        "TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_RELEASE_PATH",
        "TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS",
        "TROGONAI_AGENT_TERMINAL_TEST_OWNER_PRESENCE",
        "TROGONAI_AGENT_TRACE_LOG",
        "TROGONAI_AGENT_TRACE_SCOPES",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "TROGONAI_AGENT_NO_OPEN_BROWSER",
        "SSH_CONNECTION",
        "SSH_CLIENT",
        "SSH_TTY",
        "TROGONAI_AGENT_HOOK_COMPONENT",
        "HERDR_SOCKET_PATH",
        "HERDR_PANE_ID",
    ] {
        if let Ok(value) = std::env::var(name) {
            environment.insert(name.into(), value);
        }
    }
    #[cfg(target_os = "macos")]
    let sandbox = fixture_policy
        .map(str::to_owned)
        .unwrap_or_else(|| sandbox_policy(Path::new(environment.get("HOME").expect("isolated HOME"))));
    #[cfg(not(target_os = "macos"))]
    let _ = fixture_policy;
    #[cfg(target_os = "macos")]
    let mut command = Command::new("/usr/bin/sandbox-exec")
        .arg("-p")
        .arg(sandbox)
        .arg(agent_binary());
    #[cfg(not(target_os = "macos"))]
    let mut command = Command::new(agent_binary());
    command.args.extend(args);
    command.with_only(environment)
}

const BUILT_AGENT_BINARY: &str = match option_env!("CARGO_BIN_EXE_trogonai-tui") {
    Some(binary) => binary,
    None => match option_env!("CARGO_BIN_EXE_trogonai-agent") {
        Some(binary) => binary,
        None => panic!("this test crate builds neither trogonai-tui nor trogonai-agent"),
    },
};

/// Names the binary under test for a re-executed test process whose working
/// directory is no longer the one the test started in.
pub const AGENT_BINARY_ENV: &str = "TROGONAI_AGENT_TEST_BINARY";

/// Fails at once, with the reason, a test that launches the binary when the
/// build has no file-tool components.
///
/// A binary built without them exits at start-up, so a test that launches it
/// would wait out its screen timeout and report a dead pane. The tests that
/// launch it are marked
/// `#[cfg_attr(trogonai_missing_tool_components, ignore = "..")]`; one that is
/// not fails here. A test that re-executes itself as a shepherd calls this in
/// the parent too, because a panic in the re-executed child only shows up
/// after the parent has waited for it.
pub fn require_tool_components() {
    if cfg!(trogonai_missing_tool_components) {
        panic!(
            "this test launches the binary, which needs the file-tool components: run \
             `mise run harness:file-tool-components`, and mark the test \
             `#[cfg_attr(trogonai_missing_tool_components, ignore = \"needs the tool components\")]` \
             so a build without them skips it"
        );
    }
}

/// The binary under test: `trogonai-tui` in the test crate that builds it,
/// which runs every command plus the interactive application, and
/// `trogonai-agent` otherwise.
///
/// Cargo hands the test an absolute path. Bazel hands it a path relative to the
/// directory the test starts in, so it is made absolute here, before anything
/// changes the working directory; a re-executed child that did change it reads
/// the absolute path its parent named in [`AGENT_BINARY_ENV`].
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "a re-executed test child receives the binary path from its parent through the process environment, which this test crate has no injected `Environment` to carry"
    )
)]
pub fn agent_binary() -> String {
    require_tool_components();
    if let Some(named) = std::env::var_os(AGENT_BINARY_ENV) {
        return named.to_string_lossy().into_owned();
    }
    std::path::absolute(BUILT_AGENT_BINARY)
        .expect("the binary path resolves against the working directory")
        .to_string_lossy()
        .into_owned()
}

pub struct Profile {
    home: PathBuf,
}

impl Profile {
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "Bazel names the test's scratch directory through the process environment, which this test crate has no injected `Environment` to carry"
        )
    )]
    pub fn new(label: &str, base_url: Option<&str>, notifications: bool) -> Self {
        // Bazel starts a test in a read-only runfiles tree and names a scratch
        // directory for it; Cargo has the checkout, where profiles are retained
        // for inspection.
        let root = std::env::var_os("TEST_TMPDIR").map(PathBuf::from).unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(4)
                .expect("the CLI lives inside the product Git root")
                .to_path_buf()
        });
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the clock is after 1970")
            .as_nanos();
        let ordinal = PROFILE_ORDINAL.fetch_add(1, Ordering::Relaxed);
        let home = root
            .join(".trogonai/analysis/release-pty-profiles")
            .join(format!("{label}-{stamp}-{}-{ordinal}", std::process::id()));
        std::fs::create_dir_all(home.join("workspace")).expect("retained workspace is writable");
        private_modes::create_private_dir_all(home.join(".trogonai-agent")).expect("retained profile is writable");
        let mut settings = json!({
            "context": false,
            "session_titles": false,
            "permission_mode": "ask",
            "notifications": {
                "turn_end": notifications,
                "attention_required": notifications,
                "max": false
            }
        });
        if let Some(url) = base_url {
            settings["provider"] = json!("pty");
            settings["models"] = json!({"pty":"pty/model"});
            settings["providers"] = json!({"pty": {
                "protocol":"openai-chat-completions", "base_url":url,
                "auth":{"type":"none"}, "tool_choice_mode":"send"
            }});
        }
        private_modes::write_private(home.join(".trogonai-agent/settings.json"), settings.to_string())
            .expect("retained settings are writable");
        Self {
            home: home.canonicalize().expect("retained home exists"),
        }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn workspace(&self) -> PathBuf {
        self.home.join("workspace")
    }

    pub fn enable_project_context(&self) {
        self.set_setting("context", json!(true));
    }

    /// Sets one top-level key in the profile's settings.
    pub fn set_setting(&self, key: &str, value: Value) {
        self.update_settings(|settings| settings[key] = value);
    }

    pub fn update_settings(&self, update: impl FnOnce(&mut Value)) {
        let path = self.home.join(".trogonai-agent/settings.json");
        let mut settings: Value =
            serde_json::from_slice(&std::fs::read(&path).expect("retained settings are readable"))
                .expect("retained settings are JSON");
        update(&mut settings);
        std::fs::write(path, settings.to_string()).expect("retained settings are writable");
    }

    pub fn only_session_id(&self) -> String {
        let sessions: Vec<_> = std::fs::read_dir(self.home.join(".trogonai-agent/sessions"))
            .expect("the production TUI persisted its sessions")
            .map(|entry| entry.expect("session entry"))
            .filter(|entry| entry.path().join("session.json").is_file())
            .collect();
        assert_eq!(sessions.len(), 1, "exactly the driven session was saved");
        sessions[0]
            .file_name()
            .into_string()
            .expect("a generated session ID is text")
    }

    pub fn events_path(&self, session: &str) -> PathBuf {
        self.home
            .join(".trogonai-agent/sessions")
            .join(session)
            .join("events.jsonl")
    }

    pub fn has_committed_turn(&self) -> bool {
        self.committed_turn_count() > 0
    }

    pub fn recovery_checkpoint(&self) -> Option<trogonai_harness_session::RecoveryCheckpoint> {
        self.saved_state().recovery_checkpoint
    }

    /// How many turns the only saved session holds; none while no session
    /// has been saved yet or a write is still landing.
    pub fn committed_turn_count(&self) -> usize {
        self.saved_turns().len()
    }

    /// The turns the only saved session holds; none while no session has
    /// been saved yet or a write is still landing.
    ///
    /// An event-log fixture that holds committed turns without the frames
    /// that start a session still yields those turns, read frame by frame.
    pub fn saved_turns(&self) -> Vec<trogonai_harness_types::HistoryTurn> {
        let Some(directory) = only_saved_session_dir(&self.home.join(".trogonai-agent/sessions")) else {
            return Vec::new();
        };
        match load_saved_session_state(&directory) {
            Ok(state) => state.history.turns().to_vec(),
            Err(_) => committed_event_log_turns(&directory),
        }
    }

    /// The only saved session's durable state, as the product reads it back.
    pub fn saved_state(&self) -> trogonai_harness_session::DurableSessionState {
        saved_session_state(&self.home.join(".trogonai-agent/sessions").join(self.only_session_id()))
    }
}

/// Reads a saved session's durable state through the production loaders, in
/// whichever format the session was written: the conversation format new
/// sessions use, or the older event log.
pub fn saved_session_state(directory: &Path) -> trogonai_harness_session::DurableSessionState {
    load_saved_session_state(directory).unwrap_or_else(|error| panic!("{}: {error}", directory.display()))
}

fn load_saved_session_state(directory: &Path) -> Result<trogonai_harness_session::DurableSessionState, String> {
    let id = directory
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| trogonai_harness_types::SessionId::new(name).ok())
        .ok_or("a session directory is named for its id")?;
    let store = trogonai_harness_host::private_state::PrivateStore::new(
        trogonai_harness_host_native::private_state::open_private_dir(directory)
            .map_err(|error| format!("the session directory opens: {error:?}"))?,
    );
    let conversation = futures_executor::block_on(
        trogonai_harness_session::conversation_storage::load_conversation_state_if_present(&store, &id),
    )
    .map_err(|error| format!("the conversation loader accepts it: {error:?}"))?;
    if let Some(state) = conversation {
        return Ok(state);
    }
    let log = std::fs::read_to_string(directory.join("events.jsonl"))
        .map_err(|error| format!("the event log reads: {error}"))?;
    trogonai_harness_session::event_log::reduce_jsonl(&log, None)
        .map(|reduction| reduction.state)
        .map_err(|error| format!("the event-log reducer accepts it: {error:?}"))
}

/// The state of the only session saved under `sessions`, or `None` while
/// there is none or it does not read back yet.
/// The only directory under `sessions` with a session manifest in it.
fn only_saved_session_dir(sessions: &Path) -> Option<std::path::PathBuf> {
    let mut saved = std::fs::read_dir(sessions)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join("session.json").is_file());
    let directory = saved.next()?;
    saved.next().is_none().then_some(directory)
}

/// The turns committed in an event log's whole frames, skipping any frame
/// that does not decode.
fn committed_event_log_turns(directory: &Path) -> Vec<trogonai_harness_types::HistoryTurn> {
    let log = std::fs::read_to_string(directory.join("events.jsonl")).unwrap_or_default();
    log.split_inclusive('\n')
        .filter_map(|line| trogonai_harness_session::event_log::decode_frame(line).ok())
        .filter_map(|frame| match frame.event {
            trogonai_harness_session::event_log::Event::HistoryTurnCommitted(payload) => Some(payload.turn),
            _ => None,
        })
        .collect()
}

/// Whether an event log line commits a turn, in either the live or the
/// reopened log format.
pub fn is_turn_commit(line: &str) -> bool {
    line.contains("\"turn_completed\"") || line.contains("\"kind\":\"history_turn_committed\"")
}

/// One `read_tool_result` call inside a [`Reply::ReadsStored`] turn.
pub struct StoredRead {
    pub id: &'static str,
    pub source_call_id: &'static str,
    pub arguments_for: fn(&str) -> Value,
}

fn saved_output_handle<'a>(request: &'a Value, source_call_id: &str) -> &'a str {
    let source = request["messages"]
        .as_array()
        .expect("model request messages")
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == source_call_id)
        .expect("this request contains the stored source tool result");
    let content = source["content"].as_str().expect("source tool result text");
    ["handle=\"", "\"full_output_handle\":\""]
        .iter()
        .find_map(|marker| content.split_once(marker))
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(handle, _)| handle)
        .unwrap_or_else(|| panic!("the source result names no saved output: {content}"))
}

pub enum Reply {
    Text(&'static str),
    DropBeforeHeaders,
    Error(&'static str),
    Refusal(&'static str),
    RateLimited(&'static str),
    /// A rate limit whose `Retry-After` is a quota window, not congestion, so
    /// the turn pauses instead of waiting it out.
    RateLimitedForHours(&'static str),
    QuotaExhausted,
    QuotaRefusal(Value),
    TextWithUsage(&'static str),
    /// Text the provider cut at its output limit.
    TruncatedText(&'static str),
    RichUsageText {
        text: &'static str,
        usage: Value,
    },
    ToolWithUsage {
        id: &'static str,
        name: &'static str,
        arguments: Value,
        usage: Value,
    },
    PendingStream(&'static str),
    Interrupted(&'static str),
    HeldText(&'static str),
    HeldTextWithDelayedCompletion {
        text: &'static str,
        delay: Duration,
    },
    Shell {
        id: &'static str,
        command: &'static str,
    },
    /// A shell call sent only after `delay`, so the terminal can be put in a
    /// known state, such as another screen being open, before it arrives.
    DelayedShell {
        id: &'static str,
        command: &'static str,
        delay: Duration,
    },
    Tools(Vec<(&'static str, &'static str, Value)>),
    Tool {
        id: &'static str,
        name: &'static str,
        arguments: Value,
    },
    /// A tool call sent only after `delay`, like [`Reply::DelayedShell`].
    DelayedTool {
        id: &'static str,
        name: &'static str,
        arguments: Value,
        delay: Duration,
    },
    TextThenTool {
        text: &'static str,
        id: &'static str,
        name: &'static str,
        arguments: Value,
    },
    /// A tool call naming a terminal session only known once an earlier
    /// call started it; see [`Provider::bind_session`].
    ToolFor {
        id: &'static str,
        name: &'static str,
        arguments_for: fn(&str) -> Value,
    },
    ToolFromResult {
        id: &'static str,
        name: &'static str,
        source_call_id: &'static str,
        arguments_for: fn(&str) -> Value,
    },
    /// A `read_tool_result` call for the handle a large earlier result was
    /// stored under, which is only known once that result is in the request.
    ReadStored {
        id: &'static str,
        source_call_id: &'static str,
        arguments_for: fn(&str) -> Value,
    },
    /// Several `read_tool_result` calls in one assistant turn, so they run in
    /// parallel.
    ReadsStored(&'static [StoredRead]),
}

impl Reply {
    fn held_completion_delay(&self) -> Option<Duration> {
        match self {
            Self::HeldText(_) => Some(Duration::ZERO),
            Self::HeldTextWithDelayedCompletion { delay, .. } => Some(*delay),
            _ => None,
        }
    }

    fn body(&self, bound_session: Option<&str>, request: &Value) -> String {
        if let Self::QuotaRefusal(body) = self {
            return body.to_string();
        }
        if matches!(self, Self::QuotaExhausted) {
            return json!({"error":{"code":"insufficient_quota"}}).to_string();
        }
        if let Self::Error(message) = self {
            return format!("data: {}\n\n", json!({"error":{"message":message}}));
        }
        if let Self::Refusal(message) | Self::RateLimited(message) | Self::RateLimitedForHours(message) = self {
            return json!({"error":{"message":message}}).to_string();
        }
        if let Self::PendingStream(text)
        | Self::Interrupted(text)
        | Self::HeldText(text)
        | Self::HeldTextWithDelayedCompletion { text, .. } = self
        {
            return format!(
                "data: {}\n\n",
                json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]})
            );
        }
        let (delta, finish) = match self {
            Self::TruncatedText(text) => (json!({"content":text}), "length"),
            Self::Text(text) | Self::TextWithUsage(text) | Self::RichUsageText { text, .. } => {
                (json!({"content":text}), "stop")
            }
            Self::DropBeforeHeaders => unreachable!("a dropped connection has no response body"),
            Self::Error(_) => unreachable!("error streams have no completion frame"),
            Self::Refusal(_)
            | Self::RateLimited(_)
            | Self::RateLimitedForHours(_)
            | Self::QuotaExhausted
            | Self::QuotaRefusal(_) => {
                unreachable!("refusals have no stream")
            }
            Self::PendingStream(_)
            | Self::Interrupted(_)
            | Self::HeldText(_)
            | Self::HeldTextWithDelayedCompletion { .. } => {
                unreachable!("pending streams have no terminal frame")
            }
            Self::Tool { id, name, arguments }
            | Self::DelayedTool {
                id, name, arguments, ..
            }
            | Self::ToolWithUsage {
                id, name, arguments, ..
            } => (
                json!({"tool_calls":[{
                    "index":0, "id":id, "type":"function", "function":{
                        "name":name, "arguments":arguments.to_string()
                    }
                }]}),
                "tool_calls",
            ),
            Self::Tools(calls) => (
                json!({"tool_calls": calls.iter().enumerate().map(|(index, (id, name, arguments))| {
                    json!({"index": index, "id": id, "type": "function", "function": {
                        "name": name, "arguments": arguments.to_string()
                    }})
                }).collect::<Vec<_>>()}),
                "tool_calls",
            ),
            Self::TextThenTool {
                text,
                id,
                name,
                arguments,
            } => (
                json!({"content":text,"tool_calls":[{
                    "index":0, "id":id, "type":"function", "function":{
                        "name":name, "arguments":arguments.to_string()
                    }
                }]}),
                "tool_calls",
            ),
            Self::ToolFor {
                id,
                name,
                arguments_for,
            } => (
                json!({"tool_calls":[{
                    "index":0, "id":id, "type":"function", "function":{
                        "name":name,
                        "arguments":arguments_for(
                            bound_session.expect("a bound session before a call that names it")
                        ).to_string()
                    }
                }]}),
                "tool_calls",
            ),
            Self::ToolFromResult {
                id,
                name,
                source_call_id,
                arguments_for,
            } => {
                let source = request["messages"]
                    .as_array()
                    .expect("model request messages")
                    .iter()
                    .find(|message| message["role"] == "tool" && message["tool_call_id"] == *source_call_id)
                    .expect("this request contains the correlated source tool result");
                let result: Value = serde_json::from_str(source["content"].as_str().expect("source tool result text"))
                    .expect("source tool result JSON");
                assert_eq!(
                    result["state"], "running",
                    "the source actually published a running job"
                );
                let session = result["session_id"]
                    .as_str()
                    .filter(|session| !session.is_empty())
                    .expect("the running source result published its session");
                (
                    json!({"tool_calls":[{
                        "index":0, "id":id, "type":"function", "function":{
                            "name":name, "arguments":arguments_for(session).to_string()
                        }
                    }]}),
                    "tool_calls",
                )
            }
            Self::ReadStored {
                id,
                source_call_id,
                arguments_for,
            } => {
                let source = request["messages"]
                    .as_array()
                    .expect("model request messages")
                    .iter()
                    .find(|message| message["role"] == "tool" && message["tool_call_id"] == *source_call_id)
                    .expect("this request contains the stored source tool result");
                let content = source["content"].as_str().expect("source tool result text");
                let handle = ["handle=\"", "\"full_output_handle\":\""]
                    .iter()
                    .find_map(|marker| content.split_once(marker))
                    .and_then(|(_, rest)| rest.split_once('"'))
                    .map(|(handle, _)| handle)
                    .unwrap_or_else(|| panic!("the source result names no saved output: {content}"));
                (
                    json!({"tool_calls":[{
                        "index":0, "id":id, "type":"function", "function":{
                            "name":"read_tool_result", "arguments":arguments_for(handle).to_string()
                        }
                    }]}),
                    "tool_calls",
                )
            }
            Self::ReadsStored(reads) => (
                json!({"tool_calls":reads.iter().enumerate().map(|(index, read)| json!({
                    "index":index, "id":read.id, "type":"function", "function":{
                        "name":"read_tool_result",
                        "arguments":(read.arguments_for)(saved_output_handle(
                            request,
                            read.source_call_id,
                        )).to_string()
                    }
                })).collect::<Vec<_>>()}),
                "tool_calls",
            ),
            Self::Shell { id, command } | Self::DelayedShell { id, command, .. } => (
                json!({"tool_calls":[{
                    "index":0, "id":id, "type":"function", "function":{
                        "name":"shell_session", "arguments":json!({
                            "action":"run", "command":command,
                            "profile":"clean", "yield_time_ms":1000
                        }).to_string()
                    }
                }]}),
                "tool_calls",
            ),
        };
        let mut terminal = json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]});
        if matches!(self, Self::TextWithUsage(_) | Self::TruncatedText(_)) {
            terminal["usage"] = json!({"prompt_tokens":9,"completion_tokens":5,"total_tokens":14});
        }
        if let Self::RichUsageText { usage, .. } | Self::ToolWithUsage { usage, .. } = self {
            terminal["usage"] = usage.clone();
        }
        format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
            terminal
        )
    }
}

pub struct Provider {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    transcript: Mutex<Option<PathBuf>>,
    stop: Arc<AtomicBool>,
    stream_disconnected: Arc<AtomicBool>,
    finished_held_requests: Arc<AtomicUsize>,
    held_completions: Arc<Mutex<BTreeMap<usize, Duration>>>,
    bound_session: Arc<Mutex<Option<String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Provider {
    pub fn new(replies: Vec<Reply>) -> Self {
        Self::serving(replies, false, false)
    }

    /// Answers session-title requests, which carry no tool list, with a fixed
    /// title outside the script. The title worker races the first model turn
    /// to the socket, so a script that spends a reply on it assigns replies to
    /// the wrong requests whenever the worker loses.
    pub fn with_titles_apart(replies: Vec<Reply>) -> Self {
        Self::serving(replies, true, false)
    }

    pub fn hosted(replies: Vec<Reply>) -> Self {
        Self::serving(replies, false, true)
    }

    fn serving(replies: Vec<Reply>, titles_apart: bool, hosted: bool) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback fixture binds");
        let url = format!("http://{}/v1", listener.local_addr().expect("fixture address"));
        listener.set_nonblocking(true).expect("bounded fixture");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let stream_disconnected = Arc::new(AtomicBool::new(false));
        let disconnected = Arc::clone(&stream_disconnected);
        let finished_held_requests = Arc::new(AtomicUsize::new(0));
        let finished = Arc::clone(&finished_held_requests);
        let held_completions = Arc::new(Mutex::new(BTreeMap::new()));
        let completed = Arc::clone(&held_completions);
        let bound_session = Arc::new(Mutex::new(None::<String>));
        let bound = Arc::clone(&bound_session);
        let thread = std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            let mut pending_connections = Vec::new();
            while !stopped.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream
                            .set_nonblocking(true)
                            .expect("idle connections do not block accepts");
                        pending_connections.push(stream);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(error) => panic!("fixture accept failed: {error}"),
                }
                pending_connections.retain(|stream| match stream.peek(&mut [0_u8; 1]) {
                    Ok(0) => false,
                    Ok(_) => true,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => true,
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                        ) =>
                    {
                        false
                    }
                    Err(error) => panic!("fixture connection probe: {error}"),
                });
                let Some(index) = pending_connections
                    .iter()
                    .position(|stream| stream.peek(&mut [0_u8; 1]).is_ok_and(|count| count > 0))
                else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let mut stream = pending_connections.remove(index);
                let Some(request) = read_model_request(&mut stream, IDLE_TIMEOUT, HANG_GUARD, hosted) else {
                    continue;
                };
                let request_number = {
                    let mut requests = recorded.lock().expect("fixture requests");
                    requests.push(request.clone());
                    requests.len()
                };
                let reply = if titles_apart && !request["tools"].is_array() {
                    Reply::Text("Title")
                } else {
                    match replies.next() {
                        Some(Reply::DropBeforeHeaders) => continue,
                        Some(reply) => reply,
                        None => {
                            drop(stream);
                            panic!("no unexpected provider request");
                        }
                    }
                };
                let body = reply.body(bound.lock().expect("bound session").as_deref(), &request);
                if matches!(reply, Reply::PendingStream(_)) || reply.held_completion_delay().is_some() {
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{body}\r\n", body.len()).expect("pending fixture response");
                    stream
                        .set_read_timeout(Some(Duration::from_millis(100)))
                        .expect("bounded disconnect wait");
                    let mut byte = [0_u8; 1];
                    let mut completion_started = None;
                    while !stopped.load(Ordering::SeqCst) {
                        if let Some(delay) = reply.held_completion_delay()
                            && finished.load(Ordering::SeqCst) >= request_number
                        {
                            let started = completion_started.get_or_insert_with(Instant::now);
                            if started.elapsed() >= delay {
                                let end = format!(
                                    "data: {}\n\ndata: [DONE]\n\n",
                                    json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})
                                );
                                match write!(stream, "{:x}\r\n{end}\r\n0\r\n\r\n", end.len()) {
                                    Ok(()) => {}
                                    Err(error)
                                        if matches!(
                                            error.kind(),
                                            std::io::ErrorKind::BrokenPipe
                                                | std::io::ErrorKind::ConnectionReset
                                                | std::io::ErrorKind::ConnectionAborted
                                        ) =>
                                    {
                                        disconnected.store(true, Ordering::SeqCst);
                                        break;
                                    }
                                    Err(error) => panic!("held response finishes: {error}"),
                                }
                                completed
                                    .lock()
                                    .expect("held completions")
                                    .insert(request_number, started.elapsed());
                                break;
                            }
                        }
                        match stream.read(&mut byte) {
                            Ok(0) => {
                                disconnected.store(true, Ordering::SeqCst);
                                break;
                            }
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                                ) =>
                            {
                                disconnected.store(true, Ordering::SeqCst);
                                break;
                            }
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                                ) => {}
                            other => panic!("unexpected pending stream input: {other:?}"),
                        }
                    }
                } else if matches!(
                    reply,
                    Reply::RateLimited(_) | Reply::QuotaExhausted | Reply::QuotaRefusal(_)
                ) {
                    write!(stream, "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nRetry-After: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).expect("fixture rate limit");
                } else if matches!(reply, Reply::RateLimitedForHours(_)) {
                    write!(stream, "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nRetry-After: 7200\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).expect("fixture quota-window rate limit");
                } else if matches!(reply, Reply::Refusal(_)) {
                    write!(stream, "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).expect("fixture refusal");
                } else {
                    if let Reply::DelayedShell { delay, .. } | Reply::DelayedTool { delay, .. } = &reply {
                        std::thread::sleep(*delay);
                    }
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).expect("fixture response");
                }
            }
        });
        Self {
            url,
            requests,
            transcript: Mutex::new(None),
            stop,
            stream_disconnected,
            finished_held_requests,
            held_completions,
            bound_session,
            thread: Some(thread),
        }
    }

    /// Names the session later [`Reply::ToolFor`] calls are about.
    pub fn bind_session(&self, session: &str) {
        *self.bound_session.lock().expect("bound session") = Some(session.to_owned());
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn retain_requests(&self, profile: &Profile) {
        *self.transcript.lock().expect("request transcript") =
            Some(profile.home().join("provider-requests.internal.trogonai.md"));
    }

    pub fn request_count(&self) -> usize {
        self.requests.lock().expect("fixture requests").len()
    }

    pub fn held_completion_elapsed(&self, number: usize) -> Option<Duration> {
        self.held_completions
            .lock()
            .expect("held completions")
            .get(&number)
            .copied()
    }

    pub fn requests(&self) -> Vec<Value> {
        self.requests.lock().expect("fixture requests").clone()
    }

    pub fn stream_disconnected(&self) -> bool {
        self.stream_disconnected.load(Ordering::SeqCst)
    }

    pub fn finish_held_request(&self, number: usize) {
        self.finished_held_requests.store(number, Ordering::SeqCst);
    }

    pub fn request(&self, index: usize) -> Value {
        self.request_while(index, || true)
    }

    /// Waits for provider request `index` under [`HANG_GUARD`], failing at
    /// once if `running` reports that the process which would send it ended.
    pub fn request_while(&self, index: usize, running: impl FnMut() -> bool) -> Value {
        self.request_while_within(index, HANG_GUARD, running)
    }

    fn request_while_within(&self, index: usize, within: Duration, mut running: impl FnMut() -> bool) -> Value {
        let deadline = Instant::now() + within;
        loop {
            if let Some(request) = self.requests().get(index) {
                return request.clone();
            }
            assert!(running(), "the process ended before provider request {index}");
            assert!(Instant::now() < deadline, "provider request {index} never arrived");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let result = self.thread.take().map(|thread| thread.join());
        if let Some(path) = self.transcript.lock().expect("request transcript").as_ref() {
            let requests = self.requests.lock().expect("fixture requests");
            std::fs::write(path, serde_json::to_string_pretty(&*requests).expect("recorded JSON"))
                .expect("the isolated request transcript is retained");
        }
        if !std::thread::panicking()
            && let Some(result) = result
        {
            result.expect("the fixture must not panic");
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Value> {
    read_request_with_deadlines(stream, IDLE_TIMEOUT, HANG_GUARD)
}

fn read_request_with_deadlines(stream: &mut TcpStream, idle: Duration, hang_guard: Duration) -> Option<Value> {
    read_model_request(stream, idle, hang_guard, false)
}

fn read_model_request(stream: &mut TcpStream, idle: Duration, hang_guard: Duration, hosted: bool) -> Option<Value> {
    stream
        .set_nonblocking(false)
        .expect("accepted fixture streams use bounded blocking I/O");
    let mut read_timeout = idle;
    stream.set_read_timeout(Some(read_timeout)).expect("bounded idle reads");
    stream.set_write_timeout(Some(hang_guard)).expect("bounded writes");
    let mut header = Vec::new();
    let mut byte = [0_u8; 1];
    while !header.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) if header.is_empty() => return None,
            Err(error)
                if header.is_empty()
                    && matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
            {
                return None;
            }
            Ok(1) => {
                if header.is_empty() {
                    read_timeout = hang_guard;
                    stream
                        .set_read_timeout(Some(read_timeout))
                        .expect("a started request gets the hang guard");
                }
            }
            other => panic!("fixture request headers after {read_timeout:?}: {other:?}"),
        }
        header.push(byte[0]);
        assert!(header.len() < 64 * 1024, "bounded request headers");
    }
    let header = String::from_utf8(header).expect("HTTP request headers");
    assert!(header.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
    if hosted {
        assert!(
            header
                .to_ascii_lowercase()
                .contains("authorization: bearer test-only\r\n")
        );
    } else {
        assert!(!header.to_ascii_lowercase().contains("authorization:"));
    }
    let length = header
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().expect("content length"))
        })
        .expect("request content length");
    assert!(length < 4 * 1024 * 1024, "bounded request body");
    let mut body = vec![0; length];
    stream.read_exact(&mut body).expect("fixture request body");
    let request: Value = serde_json::from_slice(&body).expect("chat completions request");
    assert_eq!(request["model"], "pty/model");
    assert_eq!(request["stream"], true);
    Some(request)
}

/// Sends the request in one write, so the fixture's bounded reads never wait for a client that lost its CPU
/// between two fragments.
fn send_chat_request(stream: &mut TcpStream, body: &str) {
    let request = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).expect("the request is written");
}

#[test]
fn a_request_that_started_may_pause_longer_than_the_idle_timeout() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback fixture binds");
    let mut client = TcpStream::connect(listener.local_addr().expect("fixture address")).expect("client connects");
    let (mut accepted, _) = listener.accept().expect("fixture accepts the client");
    let request = json!({"model":"pty/model","stream":true,"messages":[{"role":"user","content":"paused request"}]});
    let body = request.to_string();
    let header = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let (first, remaining) = body.as_bytes().split_at(body.len() / 2);
    let mut prefix = header.into_bytes();
    prefix.extend_from_slice(first);
    client.write_all(&prefix).expect("the first fragment is sent");
    let remaining = remaining.to_vec();
    let delay = Duration::from_millis(200);
    let writer = std::thread::spawn(move || {
        std::thread::sleep(delay);
        client.write_all(&remaining).expect("the remaining fragment is sent");
    });
    let received = read_request_with_deadlines(&mut accepted, Duration::from_millis(50), Duration::from_secs(5))
        .expect("a started request is not idle");
    writer.join().expect("the fragment writer finishes");
    assert_eq!(received, request);
}

#[test]
fn a_request_that_started_that_never_finishes_ends_at_the_hang_guard() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback fixture binds");
    let mut client = TcpStream::connect(listener.local_addr().expect("fixture address")).expect("client connects");
    let (mut accepted, _) = listener.accept().expect("fixture accepts the client");
    client
        .write_all(b"POST /v1/chat/completions HTTP/1.1\r\n")
        .expect("the request starts without finishing its headers");
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let client = std::thread::spawn(move || {
        let _ = release_rx.recv_timeout(Duration::from_secs(5));
        drop(client);
    });
    let idle = Duration::from_millis(50);
    let hang_guard = Duration::from_millis(300);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        read_request_with_deadlines(&mut accepted, idle, hang_guard)
    }));
    let _ = release_tx.send(());
    client.join().expect("the client holder finishes");
    let panic = outcome.expect_err("a started request that never finishes must fail at the hang guard");
    let panic = if let Some(message) = panic.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = panic.downcast_ref::<&str>() {
        (*message).to_owned()
    } else {
        "a non-string panic payload".to_owned()
    };
    assert!(
        panic.contains("WouldBlock") || panic.contains("TimedOut"),
        "the started request must fail on a read timeout, not EOF or another error: {panic}"
    );
    assert!(
        panic.contains(&format!("after {hang_guard:?}")),
        "the started request used the idle timeout instead of the hang guard: {panic}"
    );
}

#[test]
fn a_request_wait_fails_at_once_when_the_process_it_waits_on_ended() {
    let provider = Provider::new(Vec::new());
    let started = Instant::now();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        provider.request_while_within(0, Duration::from_secs(5), || false);
    }));
    let panic = outcome.expect_err("a wait for an ended process must fail");
    let panic = if let Some(message) = panic.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = panic.downcast_ref::<&str>() {
        (*message).to_owned()
    } else {
        "a non-string panic payload".to_owned()
    };
    assert!(
        panic.contains("ended before provider request 0"),
        "the wait must name the ended process: {panic}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the wait must fail at once, not at its deadline"
    );
}

#[test]
fn an_idle_provider_connection_does_not_block_an_actual_request() {
    let provider = Provider::new(vec![Reply::Text("TROGONAI_ACTIVE_CONNECTION")]);
    let address = provider
        .url()
        .strip_prefix("http://")
        .expect("loopback HTTP")
        .strip_suffix("/v1")
        .expect("fixture API path");
    let idle = TcpStream::connect(address).expect("an idle connection opens first");
    let mut active = TcpStream::connect(address).expect("the actual client connects");
    active.set_read_timeout(Some(HANG_GUARD)).expect("bounded response");
    let body = json!({"model":"pty/model", "stream":true, "messages":[]}).to_string();
    send_chat_request(&mut active, &body);
    let mut response = Vec::new();
    active
        .read_to_end(&mut response)
        .expect("the actual request is answered while the idle connection stays open");
    // A fixture that waits on the idle peer gives up after its own read timeout, drops that peer and only then
    // answers this request. A longer deadline here would accept that, so check the order instead: the idle
    // connection must still be open once the answer is in.
    idle.set_nonblocking(true)
        .expect("the idle connection is probed without waiting");
    match idle.peek(&mut [0_u8; 1]) {
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        other => panic!("the fixture waited on the idle connection before it answered: {other:?}"),
    }
    assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200 OK"));
    assert_eq!(provider.requests().len(), 1);
}

#[test]
fn an_idle_provider_connection_does_not_consume_a_scripted_response() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a private fixture listener");
    let address = listener.local_addr().expect("the listener has an address");
    let reader = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("the idle connection arrives");
        read_request(&mut stream)
    });
    let _idle = TcpStream::connect(address).expect("a client may connect before writing headers");
    assert!(
        reader
            .join()
            .expect("an idle connection is not a malformed request")
            .is_none()
    );
}

pub fn standalone_bells(bytes: &[u8]) -> usize {
    let mut osc = false;
    let mut index = 0;
    let mut bells = 0;
    while index < bytes.len() {
        match bytes[index] {
            0x1b if bytes.get(index + 1) == Some(&b']') => {
                osc = true;
                index += 1;
            }
            0x1b if osc && bytes.get(index + 1) == Some(&b'\\') => {
                osc = false;
                index += 1;
            }
            0x07 if osc => osc = false,
            0x07 => bells += 1,
            _ => {}
        }
        index += 1;
    }
    bells
}

pub fn persist_requests(profile: &Profile, provider: &Provider) {
    std::fs::write(
        profile.home().join("provider-requests.internal.trogonai.md"),
        serde_json::to_string_pretty(&provider.requests()).expect("recorded requests are JSON"),
    )
    .expect("the isolated request transcript is retained");
}

#[test]
fn a_fragmented_request_is_read_from_an_inherited_nonblocking_socket() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback fixture binds");
    listener.set_nonblocking(true).expect("nonblocking accept loop");
    let mut client =
        TcpStream::connect(listener.local_addr().expect("fixture address")).expect("actual loopback client connects");
    client
        .set_write_timeout(Some(HANG_GUARD))
        .expect("bounded client writes");
    let accept_deadline = Instant::now() + HANG_GUARD;
    let mut accepted = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < accept_deadline, "the actual client was never accepted");
                std::thread::sleep(Duration::from_millis(1));
            }
            other => panic!("the actual client is accepted: {other:?}"),
        }
    };
    accepted.set_nonblocking(true).expect("BSD inherited socket mode");
    let request =
        json!({"model":"pty/model","stream":true,"messages":[{"role":"user","content":"fragmented request"}]});
    let body = request.to_string();
    let (first, remaining) = body.as_bytes().split_at(body.len() / 2);
    let mut prefix = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    prefix.extend_from_slice(first);
    client
        .write_all(&prefix)
        .expect("the first actual request fragment is sent");
    let deadline = Instant::now() + HANG_GUARD;
    let mut available = vec![0; prefix.len()];
    loop {
        match accepted.peek(&mut available) {
            Ok(length) if length == prefix.len() => break,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("first request fragment availability: {other:?}"),
        }
        assert!(Instant::now() < deadline, "the first fragment never arrived");
        std::thread::sleep(Duration::from_millis(1));
    }
    let remaining = remaining.to_vec();
    let (start, started) = std::sync::mpsc::sync_channel(0);
    let writer = std::thread::spawn(move || {
        started.recv_timeout(HANG_GUARD).expect("the bounded parser starts");
        std::thread::sleep(Duration::from_millis(100));
        client
            .write_all(&remaining)
            .expect("the remaining request fragment is sent");
    });
    start.send(()).expect("the fragment producer starts");
    let received = read_request(&mut accepted).expect("a fragmented request is not idle");
    writer.join().expect("the actual fragment producer finishes");
    assert_eq!(received, request);
}

#[test]
fn an_exhausted_provider_retains_its_request_before_rethrowing_failure() {
    let provider = Provider::new(Vec::new());
    let profile = Profile::new("exhausted-provider-evidence", None, false);
    provider.retain_requests(&profile);
    let address = provider
        .url()
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/v1")
        .unwrap();
    let mut request = TcpStream::connect(address).unwrap();
    request.set_read_timeout(Some(HANG_GUARD)).unwrap();
    let payload = json!({"model":"pty/model", "stream":true, "messages":[]});
    let body = payload.to_string();
    send_chat_request(&mut request, &body);
    let mut response = Vec::new();
    match request.read_to_end(&mut response) {
        Ok(_) => {}
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            ) => {}
        Err(error) => panic!("the exhausted provider must close its connection: {error}"),
    }
    assert_eq!(provider.request_count(), 1);
    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(provider)));
    assert!(failure.is_err(), "unexpected requests must remain a strict failure");
    let retained: Vec<Value> =
        serde_json::from_slice(&std::fs::read(profile.home().join("provider-requests.internal.trogonai.md")).unwrap())
            .unwrap();
    assert_eq!(retained, vec![payload]);
}

#[test]
fn standalone_bells_do_not_count_osc_title_terminators() {
    assert_eq!(standalone_bells(b"\x1b]2;title\x07"), 0);
    assert_eq!(standalone_bells(b"\x07\x1b]2;title\x07\x07"), 2);
    assert_eq!(standalone_bells(b"\x1b]2;title\x1b\\\x07"), 1);
}

/// Test-driver transport for an explicitly generated fixture policy.
pub const FIXTURE_SOCKET_POLICY_ENV: &str = "TROGONAI_AGENT_RELEASE_PTY_FIXTURE_SOCKET_POLICY";

/// A UNIX endpoint this fixture actually bound and still owns.
#[cfg(unix)]
pub struct FixtureUnixSocket {
    listener: std::os::unix::net::UnixListener,
    path: PathBuf,
    device: u64,
    inode: u64,
}

#[cfg(unix)]
impl FixtureUnixSocket {
    /// Binds a fresh endpoint under its canonical parent; existing peers are refused.
    pub fn bind(path: &Path) -> std::io::Result<Self> {
        let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid fixture socket path");
        let name = path.file_name().ok_or_else(invalid)?.to_owned();
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()?;
        let path = parent.join(name);
        let text = path.to_str().ok_or_else(invalid)?;
        if text.chars().any(char::is_control) {
            return Err(invalid());
        }
        let listener = std::os::unix::net::UnixListener::bind(&path)?;
        let metadata = std::fs::symlink_metadata(&path)?;
        Ok(Self {
            listener,
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    /// The canonical address, which is data rather than sandbox authority.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A descriptor for the fixture's own server to accept from.
    pub fn try_clone_listener(&self) -> std::io::Result<std::os::unix::net::UnixListener> {
        self.listener.try_clone()
    }

    fn validate(&self) -> std::io::Result<()> {
        let metadata = std::fs::symlink_metadata(&self.path)?;
        if metadata.file_type().is_socket() && metadata.dev() == self.device && metadata.ino() == self.inode {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "fixture no longer owns this socket path",
            ))
        }
    }
}

/// The normal policy for a driver that explicitly holds this listener.
#[cfg(target_os = "macos")]
pub fn sandbox_policy_with_fixture_socket(home: &Path, socket: &FixtureUnixSocket) -> std::io::Result<String> {
    socket.validate()?;
    let path = socket
        .path()
        .to_str()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "non-UTF8 fixture socket path"))?;
    let endpoint = serde_json::to_string(path).map_err(std::io::Error::other)?;
    Ok(format!(
        "{} (allow network-outbound (remote unix-socket (path-literal {endpoint})))",
        sandbox_policy(home)
    ))
}

/// Clears ambient policy transport, then serializes only a driver's owned grant.
#[cfg(unix)]
pub fn configure_fixture_socket_policy(
    command: &mut std::process::Command,
    home: &Path,
    socket: Option<&FixtureUnixSocket>,
) -> std::io::Result<()> {
    command.env_remove(FIXTURE_SOCKET_POLICY_ENV);
    #[cfg(target_os = "macos")]
    if let Some(socket) = socket {
        command.env(
            FIXTURE_SOCKET_POLICY_ENV,
            sandbox_policy_with_fixture_socket(home, socket)?,
        );
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (home, socket);
    Ok(())
}
