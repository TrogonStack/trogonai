//! Controlled protocol fixtures over native pipes and loopback sockets.
//!
//! Default tests exercise controlled wire interoperability, not a live model,
//! browser consent, or account credentials. The ignored ACP test requires an
//! explicitly approved Gateway key via environment. ACP v1 and MCP legacy
//! revisions are deliberate.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_executor::block_on;
use selected_profile_provider_tests::{Profile as FixtureProfile, Provider, Reply};
use serde_json::{Value, json};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::fs::PermissionsExt;
use trogonai_harness_host::background_process::BackgroundProcesses as _;
use trogonai_harness_host_native::{BlockingTimer, NativeHttpTransport, NativeProcessAttach, SystemClock};
use trogonai_harness_mcp::contract::NotificationSink;
use trogonai_harness_mcp::legacy_http_sse as sse;
use trogonai_harness_mcp::legacy_streamable_http as http;
use trogonai_harness_mcp::operation_control::CancellationSources;
use trogonai_harness_mcp::stdio::elapsed_millis;
use trogonai_harness_mcp::stdio_dispatcher::{Dispatcher, DispatcherSeams, RequestOptions as StdioOptions};
use trogonai_harness_mcp::streamable_http::{PostSeams, ResponseLimits};
use trogonai_harness_types::{SessionId, ToolCallId, ToolName};

use selected_profile_provider_tests::private_modes;

/// A limit a test asserts, or a budget it hands to the product (not a hang guard; those use `HANG_GUARD`).
const WAIT: Duration = Duration::from_secs(5);
/// Hang guard for every wait on a reply or event that will come. Frame waits on a peer fail at once
/// when it exits (`Peer::frame_by`); polled conditions (`wait_until`) only end at this bound. Sized for a loaded
/// box: starting `trogonai-agent acp` took over 5 s at load 22 to 98 (#3231).
const HANG_GUARD: Duration = Duration::from_secs(120);
const FRAME_CAP: usize = 64 * 1024;
static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

enum Retention {
    Disposable,
    Preserved,
}

struct Scratch(PathBuf, Retention);

impl Scratch {
    fn new() -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "trogonai-native-protocol-{stamp}-{}",
            NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap(), Retention::Disposable)
    }

    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
        )
    )]
    fn retained_acp_home() -> Self {
        let path = std::env::var_os("TROGONAI_AGENT_LIVE_ACP_HOME")
            .map(PathBuf::from)
            .expect("set TROGONAI_AGENT_LIVE_ACP_HOME to the retained dedicated ACP profile directory");
        let metadata = std::fs::symlink_metadata(&path).expect("the retained ACP profile directory must already exist");
        assert!(
            metadata.is_dir(),
            "the retained ACP profile must be a directory, not a symlink"
        );
        let canonical = path.canonicalize().unwrap();
        let allowed = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(4)
            .unwrap()
            .join(".trogonai/live")
            .canonicalize()
            .expect("the retained live evidence root must already exist");
        assert!(
            canonical.starts_with(allowed) && canonical.file_name().is_some_and(|name| name == "home"),
            "the retained ACP profile must be inside the product live evidence root"
        );
        if let Some(normal_home) = std::env::var_os("HOME") {
            assert_ne!(
                canonical,
                PathBuf::from(normal_home).canonicalize().unwrap(),
                "the retained ACP profile cannot be the normal HOME"
            );
        }
        #[cfg(unix)]
        {
            assert_eq!(
                metadata.permissions().mode() & 0o077,
                0,
                "the retained ACP profile must not grant group or other access"
            );
        }
        Self(canonical, Retention::Preserved)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if matches!(self.1, Retention::Disposable) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

struct Peer {
    child: Child,
    input: Option<ChildStdin>,
    frames: mpsc::Receiver<Value>,
    observed: Arc<Mutex<Vec<Value>>>,
    echo_approval: Option<EchoApproval>,
    refused_callbacks: usize,
    /// Set by the reader thread when the peer's output closes, i.e. the peer exited.
    output_closed: Arc<AtomicBool>,
}

/// A handle `wait_until` uses to notice that a peer exited, usable from any thread.
#[derive(Clone)]
struct Watch(Arc<AtomicBool>);

struct EchoApproval {
    session: SessionId,
    tool: ToolName,
    transcript: PathBuf,
    approved: Option<ToolCallId>,
}

fn offered_echo_approval(
    session: &SessionId,
    tool: &ToolName,
    frame: &Value,
    observed: &[Value],
) -> Option<(ToolCallId, String)> {
    let params = &frame["params"];
    let call = &params["toolCall"];
    if frame["method"] != "session/request_permission"
        || params["sessionId"] != session.as_str()
        || call["status"] != "pending"
        || call["rawInput"] != json!({})
    {
        return None;
    }
    let id = ToolCallId::new(call["toolCallId"].as_str()?).ok()?;
    if !observed.iter().any(|notification| {
        let update = &notification["params"]["update"];
        notification["method"] == "session/update"
            && notification["params"]["sessionId"] == session.as_str()
            && update["sessionUpdate"] == "tool_call"
            && update["toolCallId"] == id.as_str()
            && update["name"] == tool.as_str()
            && update["status"] == "pending"
            && update["rawInput"] == json!({})
    }) {
        return None;
    }
    let mut once = params["options"]
        .as_array()?
        .iter()
        .filter(|option| option["kind"] == "allow_once");
    let option = once.next()?["optionId"].as_str()?.to_owned();
    if option.is_empty() || once.next().is_some() {
        return None;
    }
    Some((id, option))
}

impl Peer {
    fn spawn(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let output = child.stdout.take().unwrap();
        let (sender, frames) = mpsc::channel();
        let observed = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&observed);
        let output_closed = Arc::new(AtomicBool::new(false));
        let closed = Arc::clone(&output_closed);
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let line = line.unwrap();
                if let Ok(frame) = serde_json::from_str::<Value>(&line) {
                    seen.lock().unwrap().push(frame.clone());
                    if sender.send(frame).is_err() {
                        break;
                    }
                }
            }
            closed.store(true, Ordering::SeqCst);
        });
        Self {
            child,
            input,
            frames,
            observed,
            echo_approval: None,
            refused_callbacks: 0,
            output_closed,
        }
    }

    fn watch(&self) -> Watch {
        Watch(Arc::clone(&self.output_closed))
    }

    fn send(&mut self, frame: &Value) {
        writeln!(self.input.as_mut().unwrap(), "{frame}").unwrap();
        self.input.as_mut().unwrap().flush().unwrap();
    }

    /// The next frame the peer writes. Fails at once if the peer exits first (its output closes, so
    /// no frame can come) and after `deadline` if it is still running and silent.
    fn frame_by(&mut self, deadline: Instant, what: &str) -> Value {
        match self
            .frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(frame) => frame,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the peer exited ({:?}) before {what}", self.child.try_wait())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("the peer was still running but sent nothing for {what}"),
        }
    }

    fn next_frame(&mut self, what: &str) -> Value {
        self.frame_by(Instant::now() + HANG_GUARD, what)
    }

    fn response_with_timeout(&mut self, id: u64, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let frame = self.frame_by(deadline, &format!("the response to request {id}"));
            if frame["id"] == id && frame.get("method").is_none() {
                return frame;
            }
            if frame.get("id").is_some() && frame["method"] == "session/request_permission" {
                let offered = self.echo_approval.as_ref().and_then(|expected| {
                    if expected.approved.is_some()
                        || transcript(&expected.transcript)
                            .iter()
                            .any(|message| message["method"] == "tools/call")
                    {
                        return None;
                    }
                    offered_echo_approval(
                        &expected.session,
                        &expected.tool,
                        &frame,
                        &self.observed.lock().unwrap(),
                    )
                });
                if let Some((call_id, option)) = offered {
                    self.send(&json!({"jsonrpc":"2.0", "id":frame["id"], "result":{"outcome":{"outcome":"selected", "optionId":option}}}));
                    self.echo_approval.as_mut().unwrap().approved = Some(call_id);
                    eprintln!("ACP live: exact empty echo approved with the offered allow_once option");
                } else {
                    self.send(
                        &json!({"jsonrpc":"2.0", "id":frame["id"], "result":{"outcome":{"outcome":"cancelled"}}}),
                    );
                    self.refused_callbacks += 1;
                    eprintln!("ACP gap: an unexpected permission request was refused");
                }
            } else if frame.get("id").is_some() && frame.get("method").is_some() {
                self.send(&json!({"jsonrpc":"2.0", "id":frame["id"], "error":{"code":-32601,"message":"No client capability for this method"}}));
                self.refused_callbacks += 1;
                eprintln!("ACP gap: an unadvertised client callback was refused");
            }
        }
    }

    fn exit_after_eof(&mut self) {
        self.input = None;
        wait_until("the peer to exit after stdin EOF", &[], || {
            self.child.try_wait().unwrap().is_some()
        });
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

/// Polls `ready` until it holds. Fails at once, naming `what`, if a watched peer exits first (then the
/// condition cannot come true, like `Peer::frame_by`), and after `HANG_GUARD` if nothing happens.
/// `ready` is checked before the peers, so a condition that held before a peer exited still succeeds.
/// Pass no peers where the condition is a process ending or the peer is already gone.
fn wait_until(what: &str, peers: &[Watch], mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + HANG_GUARD;
    while !ready() {
        if peers.iter().any(|peer| peer.0.load(Ordering::SeqCst)) {
            // The peer may have written what we wait for just before it exited.
            assert!(ready(), "a peer exited before {what}");
            return;
        }
        assert!(Instant::now() < deadline, "{what} did not happen before the hang guard");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mcp_wire_server.py")
}

#[derive(Clone, Copy)]
enum Transport {
    Stdio,
    Http,
    Sse,
}

impl Transport {
    const fn name(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Sse => "sse",
        }
    }
}

#[derive(Default)]
struct Notices {
    frames: Mutex<Vec<Value>>,
    stop: Option<Arc<AtomicBool>>,
}

impl NotificationSink for Notices {
    fn notify(&self, frame: &Value) {
        self.frames.lock().unwrap().push(frame.clone());
        if frame["method"] == "notifications/resources/updated"
            && let Some(stop) = &self.stop
        {
            stop.store(true, Ordering::SeqCst);
        }
    }
}

enum Client {
    Stdio(Dispatcher),
    Http(http::Client),
    Sse(Box<sse::Connection>),
}

struct Wire {
    client: Client,
    clock: SystemClock,
    timer: BlockingTimer,
    native: NativeHttpTransport,
    log: PathBuf,
    _peer: Option<Peer>,
}

impl Wire {
    fn open(transport: Transport, log: &Path) -> Self {
        Self::open_with_slow_ack_gate(transport, log, None)
    }

    fn open_with_slow_ack_gate(transport: Transport, log: &Path, gate: Option<&Path>) -> Self {
        let clock = SystemClock::new();
        let timer = BlockingTimer;
        let native = NativeHttpTransport::new();
        let deadline = elapsed_millis(&clock).saturating_add(5_000);
        let (client, peer) = match transport {
            Transport::Stdio => {
                let command = trogonai_harness_host::Command::new("python3")
                    .arg(fixture().to_string_lossy())
                    .arg("stdio")
                    .arg(log.to_string_lossy());
                (
                    Client::Stdio(
                        block_on(Dispatcher::start(&NativeProcessAttach::new(), command, 1, FRAME_CAP)).unwrap(),
                    ),
                    None,
                )
            }
            Transport::Http | Transport::Sse => {
                let mut command = Command::new("python3");
                command
                    .arg(fixture())
                    .arg(transport.name())
                    .arg(log)
                    .env_remove("TROGONAI_AGENT_MCP_FIXTURE_SLOW_ACK_GATE");
                if let Some(gate) = gate {
                    command.env("TROGONAI_AGENT_MCP_FIXTURE_SLOW_ACK_GATE", gate);
                }
                let mut peer = Peer::spawn(&mut command);
                let url = peer.next_frame("the fixture's endpoint announcement")["url"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let seams = PostSeams {
                    http: &native,
                    clock: &clock,
                    timer: &timer,
                };
                if matches!(transport, Transport::Http) {
                    let body = request(1, "initialize", initialize(transport)).to_string();
                    let initialized = block_on(http::initialize(
                        seams,
                        http::InitializeOptions {
                            url: &url,
                            static_headers: &[],
                            request_body: &body,
                            request_id: 1,
                            limits: limits(),
                            control: http::Control::until(deadline),
                        },
                    ))
                    .unwrap();
                    (Client::Http(initialized.client), Some(peer))
                } else {
                    let connection = block_on(sse::Connection::connect(
                        seams,
                        sse::ConnectOptions {
                            url: &url,
                            static_headers: &[],
                            initial_max_event_bytes: FRAME_CAP,
                            control: sse::Control::until(deadline),
                        },
                    ))
                    .unwrap();
                    peer.input = None;
                    (Client::Sse(Box::new(connection)), Some(peer))
                }
            }
        };
        let mut wire = Self {
            client,
            clock,
            timer,
            native,
            log: log.to_path_buf(),
            _peer: peer,
        };
        if !matches!(transport, Transport::Http) {
            let expected = initialize(transport);
            let response = wire
                .call(1, "initialize", expected.clone(), &Notices::default(), None)
                .unwrap();
            assert_eq!(response["result"]["protocolVersion"], expected["protocolVersion"]);
        }
        wire.notify("notifications/initialized", json!({}));
        wire
    }

    fn call(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        notices: &Notices,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Value, String> {
        let body = request(id, method, params).to_string();
        let seams = PostSeams {
            http: &self.native,
            clock: &self.clock,
            timer: &self.timer,
        };
        let deadline = elapsed_millis(&self.clock).saturating_add(5_000);
        let answer = match &mut self.client {
            Client::Stdio(client) => {
                let mut options = StdioOptions::new(id, &body, FRAME_CAP).within(WAIT);
                options.control.cancel_flag = cancelled;
                options.routes.notifications = Some(notices);
                block_on(client.request(
                    DispatcherSeams {
                        clock: &self.clock,
                        timer: &self.timer,
                    },
                    options,
                ))
                .map_err(|error| error.to_string())
            }
            Client::Http(client) => {
                let result = block_on(client.request(
                    seams,
                    http::RequestOptions {
                        request_id: i64::try_from(id).unwrap(),
                        request_body: &body,
                        limits: limits(),
                        sinks: http::RequestSinks {
                            notifications: Some(notices),
                            ..http::RequestSinks::default()
                        },
                        control: http::Control {
                            deadline_ms: deadline,
                            deadline_gate: None,
                            cancellation: CancellationSources {
                                caller: cancelled,
                                runtime: None,
                            },
                        },
                        committed: None,
                        precommit: None,
                    },
                ));
                if matches!(result, Err(http::LegacyError::Cancelled)) {
                    // The product sends the cancellation best-effort within a short budget and only
                    // traces a failure, which a loaded host can cause. The test claims the server
                    // receives it, so send again until the fixture has logged it.
                    let give_up = Instant::now() + HANG_GUARD;
                    loop {
                        block_on(http::send_cancellation(
                            client,
                            seams,
                            "controlled-wire",
                            id,
                            "cancelled",
                            &trogonai_harness_host::Tracer::disabled(),
                        ));
                        let delivered = transcript(&self.log).iter().any(|frame| {
                            frame["method"] == "notifications/cancelled" && frame["params"]["requestId"] == id
                        });
                        assert!(
                            Instant::now() < give_up || delivered,
                            "the server never saw the cancellation"
                        );
                        if delivered {
                            break;
                        }
                    }
                }
                result.map_err(|error| error.to_string())
            }
            Client::Sse(client) => block_on(client.request(
                seams,
                sse::RequestOptions {
                    request_id: id,
                    body: &body,
                    max_frame_bytes: FRAME_CAP,
                    control: sse::Control {
                        deadline_ms: deadline,
                        cancel_flag: cancelled,
                        lifecycle_cancel_flag: None,
                    },
                    notifications: Some(notices),
                    precommit: None,
                },
            ))
            .map_err(|error| error.to_string()),
        }?;
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert!(answer.get("error").is_none(), "{answer}");
        Ok(answer)
    }

    fn notify(&mut self, method: &str, params: Value) {
        let body = json!({"jsonrpc":"2.0", "method":method, "params":params}).to_string();
        let seams = PostSeams {
            http: &self.native,
            clock: &self.clock,
            timer: &self.timer,
        };
        let deadline = elapsed_millis(&self.clock).saturating_add(5_000);
        match &mut self.client {
            Client::Stdio(client) => block_on(client.send_notification(
                DispatcherSeams {
                    clock: &self.clock,
                    timer: &self.timer,
                },
                &body,
                WAIT,
            ))
            .unwrap(),
            Client::Http(client) => {
                block_on(client.send_notification(seams, &body, http::Control::until(deadline))).unwrap()
            }
            Client::Sse(client) => {
                block_on(client.send_notification(seams, &body, sse::Control::until(deadline), None)).unwrap()
            }
        }
    }

    fn listen(&mut self, notices: &Notices, cancelled: &AtomicBool) {
        let seams = PostSeams {
            http: &self.native,
            clock: &self.clock,
            timer: &self.timer,
        };
        let deadline = elapsed_millis(&self.clock).saturating_add(5_000);
        match &mut self.client {
            Client::Http(client) => {
                let result = block_on(client.listen_notifications(
                    seams,
                    FRAME_CAP,
                    notices,
                    http::Control {
                        deadline_ms: deadline,
                        deadline_gate: None,
                        cancellation: CancellationSources {
                            caller: Some(cancelled),
                            runtime: None,
                        },
                    },
                ));
                assert!(matches!(result, Err(http::LegacyError::Cancelled)), "{result:?}");
            }
            Client::Sse(client) => block_on(client.pump_notifications(
                seams,
                notices,
                sse::Control {
                    deadline_ms: deadline,
                    cancel_flag: Some(cancelled),
                    lifecycle_cancel_flag: None,
                },
            ))
            .unwrap(),
            Client::Stdio(_) => unreachable!("stdio dispatches notifications during requests"),
        }
    }

    /// The fixture process this wire talks to, for `wait_until`; stdio has none (the product owns its child).
    fn watch(&self) -> Vec<Watch> {
        self._peer.iter().map(Peer::watch).collect()
    }

    fn close(&mut self) {
        match &mut self.client {
            Client::Stdio(client) => block_on(client.shutdown(DispatcherSeams {
                clock: &self.clock,
                timer: &self.timer,
            })),
            Client::Http(client) => {
                // The session DELETE has the product's short `CLOSE_TIMEOUT_MS` budget, which a loaded
                // host can exhaust. The test claims closing delivers the DELETE, so retry a timeout.
                let give_up = Instant::now() + HANG_GUARD;
                let seams = PostSeams {
                    http: &self.native,
                    clock: &self.clock,
                    timer: &self.timer,
                };
                loop {
                    match block_on(client.close(seams)) {
                        Ok(()) => break,
                        Err(http::LegacyError::McpRequestTimedOut) if Instant::now() < give_up => {}
                        Err(error) => panic!("closing the HTTP session failed: {error}"),
                    }
                }
            }
            Client::Sse(client) => client.close(),
        }
    }
}

fn limits() -> ResponseLimits {
    ResponseLimits {
        max_response_bytes: FRAME_CAP,
        max_event_bytes: FRAME_CAP,
    }
}
fn initialize(transport: Transport) -> Value {
    let version = if matches!(transport, Transport::Sse) {
        "2024-11-05"
    } else {
        "2025-06-18"
    };
    json!({"protocolVersion":version, "capabilities":{}, "clientInfo":{"name":"trogonai-native-wire-test","version":"1"}})
}
fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params})
}

fn transcript(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[cfg(unix)]
fn fixture_children_are_reaped(log: &Path) -> bool {
    let children: Vec<_> = transcript(log)
        .iter()
        .filter(|frame| frame["fixture"] == "start")
        .map(|frame| {
            let raw = i32::try_from(frame["pid"].as_i64().unwrap()).unwrap();
            rustix::process::Pid::from_raw(raw).expect("fixture records its actual child PID")
        })
        .collect();
    !children.is_empty()
        && children
            .iter()
            .all(|pid| rustix::process::test_kill_process(*pid) == Err(rustix::io::Errno::SRCH))
}

fn exercise(transport: Transport) {
    let scratch = Scratch::new();
    for restart in 0..2 {
        let log = scratch.0.join(format!("wire-{restart}.jsonl"));
        let mut wire = Wire::open(transport, &log);
        let notices = Notices::default();
        let first = wire.call(2, "tools/list", json!({}), &notices, None).unwrap();
        assert_eq!(first["result"]["tools"][0]["name"], "echo_0");
        let called = wire
            .call(3, "tools/call", json!({"name":"echo_0","arguments":{}}), &notices, None)
            .unwrap();
        assert_eq!(called["result"]["content"][0]["text"], "wire-call-confirmed");
        wire.call(4, "resources/subscribe", json!({"uri":"test://note"}), &notices, None)
            .unwrap();
        wire.call(5, "tools/call", json!({"name":"change","arguments":{}}), &notices, None)
            .unwrap();
        let changed = wire.call(6, "tools/list", json!({}), &notices, None).unwrap();
        assert_eq!(changed["result"]["tools"][0]["name"], "echo_1");
        wire.call(7, "tools/call", json!({"name":"change","arguments":{}}), &notices, None)
            .unwrap();
        let read = wire
            .call(8, "resources/read", json!({"uri":"test://note"}), &notices, None)
            .unwrap();
        assert_eq!(read["result"]["contents"][0]["text"], "wire-note-2");
        assert_eq!(
            notices
                .frames
                .lock()
                .unwrap()
                .iter()
                .filter(|frame| frame["method"] == "notifications/resources/updated")
                .count(),
            2
        );
        wire.call(9, "resources/unsubscribe", json!({"uri":"test://note"}), &notices, None)
            .unwrap();
        wire.call(
            10,
            "tools/call",
            json!({"name":"change","arguments":{}}),
            &notices,
            None,
        )
        .unwrap();
        assert_eq!(notices.frames.lock().unwrap().len(), 5);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_log = log.clone();
        let trigger = Arc::clone(&cancelled);
        let fixture_peer = wire.watch();
        let cancellation = std::thread::spawn(move || {
            wait_until("the fixture to log request 11", &fixture_peer, || {
                transcript(&cancel_log).iter().any(|frame| frame["id"] == 11)
            });
            trigger.store(true, Ordering::SeqCst);
        });
        let failed = wire
            .call(
                11,
                "tools/call",
                json!({"name":"slow","arguments":{}}),
                &notices,
                Some(&cancelled),
            )
            .expect_err("pending real wire request is cancelled");
        assert!(failed.to_ascii_lowercase().contains("cancel"), "{failed}");
        cancellation.join().unwrap();
        wait_until(
            "the fixture to log the cancellation of request 11",
            &wire.watch(),
            || {
                transcript(&log)
                    .iter()
                    .any(|frame| frame["method"] == "notifications/cancelled" && frame["params"]["requestId"] == 11)
            },
        );
        wire.call(12, "tools/list", json!({}), &notices, None).unwrap();
        if !matches!(transport, Transport::Stdio) {
            wire.call(13, "resources/subscribe", json!({"uri":"test://note"}), &notices, None)
                .unwrap();
            wire.call(
                14,
                "tools/call",
                json!({"name":"publish","arguments":{}}),
                &notices,
                None,
            )
            .unwrap();
            let stopped = Arc::new(AtomicBool::new(false));
            let retained = Notices {
                frames: Mutex::new(Vec::new()),
                stop: Some(Arc::clone(&stopped)),
            };
            wire.listen(&retained, &stopped);
            assert!(
                retained
                    .frames
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|frame| frame["method"] == "notifications/resources/updated")
            );
            assert!(
                transcript(&log)
                    .iter()
                    .any(|frame| frame["fixture"] == "notification-get")
            );
            wire.call(
                15,
                "resources/unsubscribe",
                json!({"uri":"test://note"}),
                &notices,
                None,
            )
            .unwrap();
        }
        wire.close();
        if matches!(transport, Transport::Stdio) {
            wait_until("the stdio fixture to see EOF", &[], || {
                transcript(&log).iter().any(|frame| frame["fixture"] == "stdio-eof")
            });
        } else if matches!(transport, Transport::Http) {
            assert!(
                transcript(&log)
                    .iter()
                    .any(|frame| frame["fixture"] == "session-delete")
            );
        }
    }
}

#[test]
fn native_stdio_discovers_calls_reloads_retains_subscriptions_cancels_and_restarts() {
    exercise(Transport::Stdio);
}

#[test]
fn numeric_loopback_wire_fixtures_start_when_reverse_dns_is_unavailable() {
    const DNS_REFUSAL: &str = r#"
import runpy
import socket
import sys

def refuse_lookup(*_):
    raise RuntimeError("numeric loopback fixture must not consult reverse DNS")

socket.getfqdn = refuse_lookup
sys.argv = sys.argv[1:]
runpy.run_path(sys.argv[0], run_name="__main__")
"#;
    let scratch = Scratch::new();
    for transport in [Transport::Http, Transport::Sse] {
        let mut peer = Peer::spawn(
            Command::new("python3")
                .arg("-c")
                .arg(DNS_REFUSAL)
                .arg(fixture())
                .arg(transport.name())
                .arg(scratch.0.join(format!("dns-{}.jsonl", transport.name()))),
        );
        let announced =
            peer.next_frame("announcing the endpoint, which numeric loopback startup must not need reverse DNS for");
        let url = announced["url"].as_str().unwrap();
        let (address, _) = url.strip_prefix("http://").unwrap().split_once('/').unwrap();
        let (host, port) = address.rsplit_once(':').unwrap();
        assert_eq!(host, "127.0.0.1");
        assert!(port.parse::<u16>().unwrap() > 0);
        let _connection =
            std::net::TcpStream::connect(address).expect("the announced loopback fixture must be listening");
    }
}
#[test]
fn native_streamable_http_discovers_calls_reloads_retains_subscriptions_cancels_and_restarts() {
    exercise(Transport::Http);
}
#[test]
fn native_legacy_sse_discovers_calls_reloads_retains_subscriptions_cancels_and_restarts() {
    exercise(Transport::Sse);
}

#[test]
fn native_legacy_sse_cancels_a_received_post_before_its_acknowledgement() {
    let scratch = Scratch::new();
    let log = scratch.0.join("held-slow-ack.jsonl");
    let gate = scratch.0.join("slow-ack.release");
    let mut wire = Wire::open_with_slow_ack_gate(Transport::Sse, &log, Some(&gate));
    let notices = Notices::default();
    let cancelled = Arc::new(AtomicBool::new(true));
    let refused = wire.call(
        10,
        "tools/call",
        json!({"name":"slow","arguments":{}}),
        &notices,
        Some(&cancelled),
    );
    assert!(refused.unwrap_err().to_ascii_lowercase().contains("cancel"));
    assert!(!transcript(&log).iter().any(|frame| frame["id"] == 10));
    assert!(
        !transcript(&log)
            .iter()
            .any(|frame| { frame["method"] == "notifications/cancelled" && frame["params"]["requestId"] == 10 })
    );
    cancelled.store(false, Ordering::SeqCst);
    let cancel_log = log.clone();
    let trigger = Arc::clone(&cancelled);
    let fixture_peer = wire.watch();
    let cancellation = std::thread::spawn(move || {
        wait_until("the fixture to hold the slow ack of request 11", &fixture_peer, || {
            transcript(&cancel_log)
                .iter()
                .any(|frame| frame["fixture"] == "slow-ack-held" && frame["id"] == 11)
        });
        trigger.store(true, Ordering::SeqCst);
    });
    let answer = wire.call(
        11,
        "tools/call",
        json!({"name":"slow","arguments":{}}),
        &notices,
        Some(&cancelled),
    );
    let before_release = transcript(&log);
    let released = std::fs::write(&gate, b"release");
    cancellation.join().unwrap();
    released.unwrap();
    assert!(answer.unwrap_err().to_ascii_lowercase().contains("cancel"));
    assert!(
        before_release
            .iter()
            .any(|frame| { frame["fixture"] == "slow-ack-held" && frame["id"] == 11 })
    );
    assert!(
        !before_release
            .iter()
            .any(|frame| frame["fixture"] == "slow-ack-released")
    );
    assert_eq!(
        before_release
            .iter()
            .filter(|frame| frame["id"] == 11 && frame["method"] == "tools/call")
            .count(),
        1
    );
    wait_until(
        "the fixture to log the cancellation of request 11",
        &wire.watch(),
        || {
            transcript(&log)
                .iter()
                .any(|frame| frame["method"] == "notifications/cancelled" && frame["params"]["requestId"] == 11)
        },
    );
    assert_eq!(
        transcript(&log)
            .iter()
            .filter(|frame| { frame["method"] == "notifications/cancelled" && frame["params"]["requestId"] == 11 })
            .count(),
        1
    );
    wait_until(
        "the fixture to queue the late response to request 11",
        &wire.watch(),
        || {
            transcript(&log)
                .iter()
                .any(|frame| frame["fixture"] == "slow-late-response-queued" && frame["id"] == 11)
        },
    );
    cancelled.store(false, Ordering::SeqCst);
    let next = wire.call(12, "tools/list", json!({}), &notices, None).unwrap();
    assert_eq!(next["id"], 12);
    assert_eq!(next["result"]["tools"][0]["name"], "echo_0");
    wire.close();
}

fn acp_command(scratch: &Scratch) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogonai-agent"));
    command
        .args(["acp", "--model", "openai/gpt-5.6-luna"])
        .current_dir(&scratch.0)
        .env("HOME", &scratch.0)
        .env("TROGONAI_AGENT_MCP_PROTOCOL_VERSION", "2025-06-18")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_BENCH", "1")
        .env_remove("AI_GATEWAY_API_KEY")
        .env_remove("VERCEL_OIDC_TOKEN");
    command
}

fn initialize_acp(client: &mut Peer, timeout: Duration) -> Value {
    client.send(&request(1, "initialize", json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"native-acceptance-client","version":"1"}})));
    client.response_with_timeout(1, timeout)
}

fn successful_acp_response(client: &mut Peer, id: u64, phase: &str) -> Value {
    let response = client.response_with_timeout(id, HANG_GUARD);
    assert!(
        response.get("error").is_none(),
        "ACP {phase} failed with protocol error code {}",
        response["error"]["code"]
    );
    response
}

fn agent_text(client: &Peer, session: &str, start: usize) -> String {
    client.observed.lock().unwrap()[start..]
        .iter()
        .filter(|frame| {
            frame["method"] == "session/update"
                && frame["params"]["sessionId"] == session
                && frame["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
        })
        .filter_map(|frame| frame["params"]["update"]["content"]["text"].as_str())
        .collect()
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn retained_echo_workspace() -> PathBuf {
    let path = std::env::var_os("TROGONAI_AGENT_LIVE_ACP_WORKSPACE")
        .map(PathBuf::from)
        .expect("set TROGONAI_AGENT_LIVE_ACP_WORKSPACE to a retained empty dedicated workspace");
    let metadata = std::fs::symlink_metadata(&path).unwrap();
    assert!(metadata.is_dir(), "the workspace cannot be a symlink");
    let path = path.canonicalize().unwrap();
    assert!(
        path.ancestors().all(|ancestor| !ancestor.join(".git").exists()),
        "the live workspace cannot have a Git ancestor"
    );
    assert!(
        std::fs::read_dir(&path).unwrap().next().is_none(),
        "the live workspace must be empty"
    );
    #[cfg(unix)]
    {
        assert_eq!(metadata.permissions().mode() & 0o077, 0);
    }
    path
}

fn echo_workspace_settings(document: &Value, workspace: &Path) -> Value {
    let mut settings = document.clone();
    let workspaces = settings
        .as_object_mut()
        .expect("existing profile settings must be an object")
        .entry("workspaces")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .expect("existing workspace settings must be an object");
    let scoped = json!({
        "permission": {
            "*": "deny",
            "capability_search": "allow",
            "mcp_select_tool": "allow",
            "mcp_wire_echo_0": "ask"
        },
        "permission_mode": "ask",
        "max_agent_steps": 6
    });
    let name = workspace.to_str().unwrap();
    if let Some(existing) = workspaces.get(name) {
        assert!(existing == &scoped, "do not overwrite existing workspace settings");
    } else {
        workspaces.insert(name.to_owned(), scoped);
    }
    settings
}

fn private_json(path: &Path, value: &Value) {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let mut file = options.open(path).unwrap();
    serde_json::to_writer_pretty(&mut file, value).unwrap();
    writeln!(file).unwrap();
    file.sync_all().unwrap();
}

fn prepare_echo_permissions(home: &Path, workspace: &Path, stamp: u128) {
    let directory = home.join(".trogonai-agent");
    std::fs::create_dir_all(&directory).unwrap();
    assert!(std::fs::symlink_metadata(&directory).unwrap().is_dir());
    let path = directory.join("settings.json");
    let original = match std::fs::read(&path) {
        Ok(bytes) => {
            assert!(std::fs::symlink_metadata(&path).unwrap().is_file());
            serde_json::from_slice(&bytes).expect("preserve valid existing profile settings")
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => panic!("cannot inspect retained settings: {error}"),
    };
    let settings = echo_workspace_settings(&original, workspace);
    let staged = directory.join(format!("echo-settings-{stamp}.internal.trogonai.md"));
    private_json(&staged, &settings);
    std::fs::rename(staged, path).unwrap();
}

fn echo_frames() -> (SessionId, ToolName, Value, Vec<Value>) {
    let session = SessionId::new("echo-session").unwrap();
    let tool = ToolName::new("mcp_wire_echo_0").unwrap();
    let pending = json!({"method":"session/update","params":{"sessionId":session.as_str(),"update":{"sessionUpdate":"tool_call","toolCallId":"echo-call","name":tool.as_str(),"status":"pending","rawInput":{}}}});
    let question = json!({"method":"session/request_permission","id":17,"params":{"sessionId":session.as_str(),"toolCall":{"toolCallId":"echo-call","status":"pending","rawInput":{}},"options":[{"kind":"allow_always","optionId":"never-select-this"},{"kind":"allow_once","optionId":"opaque-once-choice"}]}});
    (session, tool, question, vec![pending])
}

#[test]
fn echo_approval_uses_the_offered_once_option_for_the_announced_call() {
    let (session, tool, question, observed) = echo_frames();
    let (call, option) = offered_echo_approval(&session, &tool, &question, &observed).unwrap();
    assert_eq!(call.as_str(), "echo-call");
    assert_eq!(option, "opaque-once-choice");
}

#[test]
fn echo_approval_refuses_other_sessions_calls_tools_arguments_and_options() {
    let (session, tool, question, observed) = echo_frames();
    for (pointer, value) in [
        ("/params/sessionId", json!("other-session")),
        ("/params/toolCall/toolCallId", json!("other-call")),
        ("/params/toolCall/status", json!("completed")),
        ("/params/toolCall/rawInput", json!({"command":"unexpected"})),
        ("/params/options/1/kind", json!("allow_always")),
        ("/params/options/1/optionId", json!("")),
    ] {
        let mut refused = question.clone();
        *refused.pointer_mut(pointer).unwrap() = value;
        assert!(offered_echo_approval(&session, &tool, &refused, &observed).is_none());
    }
    let mut other_tool = observed.clone();
    other_tool[0]["params"]["update"]["name"] = json!("bash");
    assert!(offered_echo_approval(&session, &tool, &question, &other_tool).is_none());
    assert!(offered_echo_approval(&session, &tool, &question, &[]).is_none());
}

#[test]
fn echo_settings_preserve_existing_profile_values_and_other_workspaces() {
    let original = json!({"model":"existing-model","workspaces":{"existing-workspace":{"permission":"deny","context":false}},"unrecognized":{"preserve":true}});
    let workspace = Path::new("echo-workspace");
    let mut changed = echo_workspace_settings(&original, workspace);
    changed["workspaces"].as_object_mut().unwrap().remove("echo-workspace");
    assert_eq!(changed, original);
    let parsed = trogonai_harness_config::settings_parse::SettingsReader::new(
        trogonai_harness_config::settings_parse::SettingsLayer::ProfileWorkspace,
    )
    .read(&echo_workspace_settings(&original, workspace)["workspaces"]["echo-workspace"])
    .unwrap();
    let rules = parsed.permission_rules.unwrap();
    assert_eq!(
        rules.decision_for_tool(
            &ToolName::new("mcp_wire_echo_0").unwrap(),
            "mcp_wire_echo_0",
            trogonai_harness_contracts::RuleDecision::None
        ),
        trogonai_harness_contracts::RuleDecision::Ask
    );
    assert!(rules.denies_all_targets_for_tool(&ToolName::new("run_command").unwrap()));
    assert!(!rules.denies_all_targets_for_tool(&ToolName::new("mcp_select_tool").unwrap()));
}

#[test]
fn read_only_echo_fixture_exposes_no_mutating_tools_and_refuses_nonempty_arguments() {
    let scratch = Scratch::new();
    let log = scratch.0.join("wire.internal.trogonai.md");
    let mut command = Command::new("python3");
    command.args([
        fixture().as_os_str(),
        std::ffi::OsStr::new("stdio-echo"),
        log.as_os_str(),
    ]);
    let mut peer = Peer::spawn(&mut command);
    peer.send(&request(
        1,
        "initialize",
        json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fixture-safety","version":"1"}}),
    ));
    assert!(peer.response_with_timeout(1, HANG_GUARD).get("error").is_none());
    peer.send(&request(2, "tools/list", json!({})));
    let listed = peer.response_with_timeout(2, HANG_GUARD);
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "echo_0");
    for (id, name, arguments) in [(3, "change", json!({})), (4, "echo_0", json!({"unexpected":true}))] {
        peer.send(&request(id, "tools/call", json!({"name":name,"arguments":arguments})));
        assert_eq!(peer.response_with_timeout(id, HANG_GUARD)["error"]["code"], -32602);
    }
    peer.send(&request(5, "tools/call", json!({"name":"echo_0","arguments":{}})));
    assert_eq!(
        peer.response_with_timeout(5, HANG_GUARD)["result"]["content"][0]["text"],
        "wire-call-confirmed"
    );
    #[cfg(unix)]
    assert!(!fixture_children_are_reaped(&log));
    peer.exit_after_eof();
    #[cfg(unix)]
    assert!(fixture_children_are_reaped(&log));
}

#[test]
fn a_disposable_native_acp_client_rejects_missing_credentials_and_shuts_down() {
    let scratch = Scratch::new();
    let mut client = Peer::spawn(&mut acp_command(&scratch));
    let initialized = initialize_acp(&mut client, HANG_GUARD);
    assert_eq!(initialized["error"]["code"], -32600);
    assert!(
        initialized["error"]["message"]
            .as_str()
            .unwrap()
            .contains("trogonai-agent needs access to Vercel AI Gateway")
    );
    client.exit_after_eof();
    assert!(!scratch.0.join(".trogonai-agent").join("chatgpt-auth.json").exists());
}

/// Reads a request head from a fixture connection, waiting up to `HANG_GUARD` for the product to
/// send it. Empty means the connection was idle: closed unused, or still unused when `stop` was
/// set or the guard ran out. Polling `stop` keeps an idle connection the product leaves open from
/// holding up the fixture's teardown for the whole guard.
fn read_request_head(connection: &mut std::net::TcpStream, stop: &AtomicBool) -> Vec<u8> {
    connection.set_write_timeout(Some(HANG_GUARD)).unwrap();
    connection.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    let started = Instant::now();
    let mut headers = Vec::new();
    let mut byte = [0];
    while !headers.ends_with(b"\r\n\r\n") {
        match connection.read(&mut byte) {
            Ok(0) if headers.is_empty() => break,
            Ok(0) => panic!("the product closed a request head half-sent"),
            Ok(_) => headers.push(byte[0]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted
                ) =>
            {
                let expired = started.elapsed() >= HANG_GUARD;
                if headers.is_empty() && (expired || stop.load(Ordering::SeqCst)) {
                    break;
                }
                assert!(!expired, "the product never finished its request head");
            }
            Err(error) => panic!("fixture request head: {error}"),
        }
        assert!(headers.len() < FRAME_CAP);
    }
    connection.set_read_timeout(Some(HANG_GUARD)).unwrap();
    headers
}

struct ProtocolModel {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    stopped: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ProtocolModel {
    fn new() -> Self {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let thread = std::thread::spawn(move || {
            let mut workers = Vec::new();
            while !stop.load(Ordering::SeqCst) {
                let (mut connection, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("controlled provider accept: {error}"),
                };
                let recorded = recorded.clone();
                let stop = Arc::clone(&stop);
                workers.push(std::thread::spawn(move || {
                connection.set_nonblocking(false).unwrap();
                let headers = read_request_head(&mut connection, &stop);
                if headers.is_empty() {
                    return;
                }
                let headers = String::from_utf8(headers).unwrap();
                assert!(headers.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
                assert!(!headers.to_ascii_lowercase().contains("authorization:"));
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap();
                assert!(length < 4 * 1024 * 1024);
                let mut body = vec![0; length];
                connection.read_exact(&mut body).unwrap();
                let request: Value = serde_json::from_slice(&body).unwrap();
                let title = request["max_tokens"] == 128 && request["messages"][0]["content"].as_str().is_some_and(|text| text.starts_with("Generate a short title for a conversation"));
                let step = {
                    let mut requests = recorded.lock().unwrap();
                    requests.push(request);
                    requests.iter().filter(|request| request["tools"].is_array()).count().saturating_sub(1)
                };
                let (delta, finish) = if title { (json!({"content":"Echo fixture"}), "stop") } else { match step {
                    0 => model_call(
                        "find",
                        "capability_search",
                        json!({"query":"wire echo","server":"wire"}),
                    ),
                    1 => model_call(
                        "select",
                        "mcp_select_tool",
                        json!({"name":"mcp_wire_echo_0"}),
                    ),
                    2 => model_call("echo", "mcp_wire_echo_0", json!({})),
                    3 => (json!({"content":"TROGONAI_ACP_CONTROLLED_ECHO_OK"}), "stop"),
                    _ => panic!("no unannounced provider request"),
                }};
                let body = format!(
                    "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                    json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]})
                );
                write!(connection, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }));
            }
            for worker in workers {
                worker.join().unwrap();
            }
        });
        Self {
            url,
            requests,
            stopped,
            thread: Some(thread),
        }
    }
}

fn model_call(id: &str, name: &str, arguments: Value) -> (Value, &'static str) {
    (
        json!({"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":arguments.to_string()}}]}),
        "tool_calls",
    )
}

impl Drop for ProtocolModel {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let result = thread.join();
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn controlled_acp_command(scratch: &Scratch) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogonai-agent"));
    command
        .args(["acp", "--model", "wire/model"])
        .env_clear()
        .env("HOME", &scratch.0)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("SHELL", "/bin/sh")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_MCP_PROTOCOL_VERSION", "2025-06-18")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_BENCH", "1")
        .current_dir(&scratch.0);
    command
}

fn controlled_provider_settings(scratch: &Scratch, model: &ProtocolModel) {
    private_modes::create_private_dir_all(scratch.0.join(".trogonai-agent")).unwrap();
    // These sessions reach the echo tool by search, step by step; none is offered up front.
    private_json(
        &scratch.0.join(".trogonai-agent/settings.json"),
        &json!({"provider":"wire","models":{"wire":"wire/model"},"session_titles":false,"context":false,
        "context_limits":{"mcp_upfront_schema_bytes":0},
        "permission_mode":"ask","permission":{"*":"deny","capability_search":"allow","mcp_select_tool":"allow","mcp_wire_echo_0":"ask"},
        "providers":{"wire":{"protocol":"openai-chat-completions","base_url":model.url,"auth":{"type":"none"},"tool_choice_mode":"send","model_metadata":{"wire/model":{"context_window":65536,"max_output_tokens":4096,"supports_tool_use":true}}}}}),
    );
}

#[test]
#[cfg(unix)]
fn actual_native_acp_awaits_http_cleanup_for_reattach_replacement_and_eof() {
    for transition in ["reattach", "replace", "eof"] {
        let scratch = Scratch::new();
        let model = ProtocolModel::new();
        controlled_provider_settings(&scratch, &model);
        let log = scratch.0.join("controlled-acp-cleanup.internal.trogonai.md");
        let mut fixture_peer = Peer::spawn(Command::new("python3").arg(fixture()).arg("http").arg(&log));
        let announced = fixture_peer.next_frame("the fixture's endpoint announcement");
        let servers = json!([{"name":"wire","type":"http","url":announced["url"],"headers":[]}]);
        let mut client = Peer::spawn(&mut controlled_acp_command(&scratch));
        assert!(initialize_acp(&mut client, HANG_GUARD).get("error").is_none());
        client.send(&request(
            2,
            "session/new",
            json!({"cwd":scratch.0,"mcpServers":servers}),
        ));
        let created = client.response_with_timeout(2, HANG_GUARD);
        assert!(created.get("error").is_none(), "actual HTTP session/new: {created}");
        let mut session = created["result"]["sessionId"].as_str().unwrap().to_owned();
        assert_eq!(
            transcript(&log)
                .iter()
                .filter(|frame| frame["fixture"] == "session-delete")
                .count(),
            0
        );
        let expected_deletes = match transition {
            "reattach" => {
                client.send(&request(
                    3,
                    "session/load",
                    json!({"sessionId":session,"cwd":scratch.0,"mcpServers":servers}),
                ));
                successful_acp_response(&mut client, 3, "active HTTP reattach");
                assert_eq!(
                    transcript(&log)
                        .iter()
                        .filter(|frame| frame["fixture"] == "session-delete")
                        .count(),
                    1,
                    "reattach response follows old transport cleanup"
                );
                2
            }
            "replace" => {
                client.send(&request(3, "session/new", json!({"cwd":scratch.0,"mcpServers":[]})));
                let replacement = client.response_with_timeout(3, HANG_GUARD);
                assert!(
                    replacement.get("error").is_none(),
                    "replacement session/new: {replacement}"
                );
                let previous = session;
                session = replacement["result"]["sessionId"].as_str().unwrap().to_owned();
                assert_ne!(session, previous);
                assert_eq!(
                    transcript(&log)
                        .iter()
                        .filter(|frame| frame["fixture"] == "session-delete")
                        .count(),
                    1,
                    "replacement response follows old transport cleanup"
                );
                1
            }
            "eof" => 1,
            _ => unreachable!(),
        };
        if transition != "eof" {
            client.send(&request(4, "session/close", json!({"sessionId":session})));
            successful_acp_response(&mut client, 4, "cleanup session/close");
        }
        client.exit_after_eof();
        assert_eq!(
            transcript(&log)
                .iter()
                .filter(|frame| frame["fixture"] == "session-delete")
                .count(),
            expected_deletes,
            "actual {transition} owns transport teardown"
        );
        assert!(
            model.requests.lock().unwrap().is_empty(),
            "lifecycle checks do not ask the model"
        );
        drop(fixture_peer);
    }
}

#[test]
#[cfg(unix)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn actual_native_acp_approves_correlated_mcp_echo_over_stdio_http_sse_and_reloads() {
    for transport in [Transport::Stdio, Transport::Http, Transport::Sse] {
        let scratch = Scratch::new();
        let model = ProtocolModel::new();
        controlled_provider_settings(&scratch, &model);
        let log = scratch.0.join("controlled-acp-wire.internal.trogonai.md");
        let mut fixture_peer = None;
        let server = if matches!(transport, Transport::Stdio) {
            let python = std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|path| path.join("python3"))
                .find(|path| path.is_file())
                .unwrap();
            json!({"name":"wire","command":python,"args":[fixture(),"stdio-echo",log],"env":[]})
        } else {
            let mut peer = Peer::spawn(Command::new("python3").arg(fixture()).arg(transport.name()).arg(&log));
            let announced = peer.next_frame("the fixture's endpoint announcement");
            assert!(
                announced["url"].is_string(),
                "fixture endpoint announcement: {announced}"
            );
            fixture_peer = Some(peer);
            json!({"name":"wire","type":transport.name(),"url":announced["url"],"headers":[]})
        };
        let servers = json!([server]);
        let mut client = Peer::spawn(&mut controlled_acp_command(&scratch));
        let initialized = initialize_acp(&mut client, HANG_GUARD);
        assert!(
            initialized.get("error").is_none(),
            "controlled ACP initialization: {initialized}"
        );
        client.send(&request(
            2,
            "session/new",
            json!({"cwd":scratch.0,"mcpServers":servers}),
        ));
        let created = client.response_with_timeout(2, HANG_GUARD);
        assert!(
            created.get("error").is_none(),
            "controlled session/new {created}; servers {servers}; wire {:?}",
            transcript(&log)
        );
        let session = SessionId::new(created["result"]["sessionId"].as_str().unwrap()).unwrap();
        client.echo_approval = Some(EchoApproval {
            session: session.clone(),
            tool: ToolName::new("mcp_wire_echo_0").unwrap(),
            transcript: log.clone(),
            approved: None,
        });
        client.send(&request(3, "session/prompt", json!({"sessionId":session.as_str(),"prompt":[{"type":"text","text":"Discover, select and execute only the exact empty read-only echo."}]})));
        let completed = successful_acp_response(&mut client, 3, "controlled echo");
        assert_eq!(completed["result"]["stopReason"], "end_turn");
        assert_eq!(client.refused_callbacks, 0);
        let approved = client
            .echo_approval
            .as_ref()
            .unwrap()
            .approved
            .as_ref()
            .expect("actual ACP permission callback");
        let frames = client.observed.lock().unwrap().clone();
        let statuses: Vec<_> = frames
            .iter()
            .filter(|frame| {
                frame["method"] == "session/update"
                    && frame["params"]["sessionId"] == session.as_str()
                    && frame["params"]["update"]["toolCallId"] == approved.as_str()
            })
            .filter_map(|frame| frame["params"]["update"]["status"].as_str())
            .collect();
        assert_eq!(
            statuses,
            ["pending", "in_progress", "completed"],
            "actual MCP lifecycle: {frames:?}; wire: {:?}",
            transcript(&log)
        );
        assert!(agent_text(&client, session.as_str(), 0).contains("TROGONAI_ACP_CONTROLLED_ECHO_OK"));
        let calls: Vec<_> = transcript(&log)
            .into_iter()
            .filter(|frame| frame["method"] == "tools/call")
            .collect();
        assert_eq!(calls.len(), 1);
        let request_id = calls[0]["id"]
            .as_u64()
            .expect("the MCP request has a numeric correlation id");
        // Each call carries its own idempotency key, so the server can answer
        // a repeat with its first result.
        let key = calls[0]["params"]["_meta"]["live.trogon/idempotencyKey"]
            .as_str()
            .expect("the MCP call names its idempotency key");
        assert!(
            key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{key}"
        );
        let mut parameters = json!({"name":"echo_0","arguments":{},"_meta":{"live.trogon/idempotencyKey":key}});
        if !matches!(transport, Transport::Sse) {
            parameters["_meta"]["progressToken"] = json!(request_id);
        }
        assert_eq!(calls[0]["params"], parameters);
        let all_requests = model.requests.lock().unwrap();
        assert_eq!(
            all_requests.len(),
            4,
            "saved session_titles=false sends the discovery/selection/call/final steps"
        );
        let requests: Vec<_> = all_requests
            .iter()
            .filter(|request| request["tools"].is_array())
            .collect();
        assert_eq!(requests.len(), 4);
        for meta in ["capability_search", "mcp_select_tool"] {
            assert!(
                requests[0]["tools"]
                    .as_array()
                    .unwrap_or_else(|| panic!("actual request tools: {}", requests[0]))
                    .iter()
                    .any(|tool| tool["function"]["name"] == meta)
            );
        }
        assert!(
            !requests[0]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["function"]["name"] == "mcp_wire_echo_0")
        );
        assert!(
            requests[2]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["function"]["name"] == "mcp_wire_echo_0")
        );
        drop(requests);
        drop(all_requests);
        client.send(&request(4, "session/close", json!({"sessionId":session.as_str()})));
        successful_acp_response(&mut client, 4, "controlled session/close");
        if matches!(transport, Transport::Stdio) {
            wait_until("the product to reap the fixture children", &[client.watch()], || {
                fixture_children_are_reaped(&log)
            });
        }
        client.exit_after_eof();
        let mut restored = Peer::spawn(&mut controlled_acp_command(&scratch));
        assert!(initialize_acp(&mut restored, HANG_GUARD).get("error").is_none());
        restored.send(&request(
            2,
            "session/load",
            json!({"sessionId":session.as_str(),"cwd":scratch.0,"mcpServers":servers}),
        ));
        let loaded = restored.response_with_timeout(2, HANG_GUARD);
        assert!(
            loaded.get("error").is_none(),
            "controlled {} process-restart load: {}",
            transport.name(),
            loaded["error"]["message"]
        );
        assert!(agent_text(&restored, session.as_str(), 0).contains("TROGONAI_ACP_CONTROLLED_ECHO_OK"));
        assert!(
            transcript(&log)
                .iter()
                .filter(|frame| frame["method"] == "tools/list")
                .count()
                >= 2
        );
        restored.send(&request(3, "session/close", json!({"sessionId":session.as_str()})));
        successful_acp_response(&mut restored, 3, "controlled restored close");
        if matches!(transport, Transport::Stdio) {
            wait_until("the product to reap the fixture children", &[restored.watch()], || {
                fixture_children_are_reaped(&log)
            });
        }
        if matches!(transport, Transport::Http) {
            assert_eq!(
                transcript(&log)
                    .iter()
                    .filter(|frame| frame["fixture"] == "session-delete")
                    .count(),
                2
            );
        }
        restored.exit_after_eof();
        assert_eq!(
            model.requests.lock().unwrap().len(),
            4,
            "reload must not invoke the model"
        );
        drop(fixture_peer);
    }
}

#[test]
#[ignore = "requires an approved Gateway key and retained dedicated TROGONAI_AGENT_LIVE_ACP_HOME"]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn approved_live_acp_initializes_prompts_reloads_cancels_installs_mcp_and_shuts_down() {
    let key = std::env::var("AI_GATEWAY_API_KEY")
        .ok()
        .filter(|key| !key.is_empty())
        .expect("inject the approved Gateway key only through the child environment");
    let scratch = Scratch::retained_acp_home();
    let mut client = Peer::spawn(acp_command(&scratch).env("AI_GATEWAY_API_KEY", key));
    let initialized = initialize_acp(&mut client, HANG_GUARD);
    assert!(
        initialized.get("error").is_none(),
        "ACP initialization returned protocol error code {}",
        initialized["error"]["code"]
    );
    assert_eq!(initialized["result"]["protocolVersion"], 1);
    assert_eq!(initialized["result"]["agentCapabilities"]["loadSession"], true);
    assert_eq!(
        initialized["result"]["agentCapabilities"]["mcpCapabilities"]["http"],
        true
    );
    assert_eq!(
        initialized["result"]["agentCapabilities"]["mcpCapabilities"]["sse"],
        true
    );
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|path| path.join("python3"))
        .find(|path| path.is_file())
        .expect("the Python fixture runtime is on PATH");
    let log = scratch.0.join("acp-mcp.jsonl");
    let servers = json!([{"name":"wire", "command":python, "args":[fixture(), "stdio", log], "env":[]}]);
    client.send(&request(
        2,
        "session/new",
        json!({"cwd":scratch.0,"mcpServers":servers}),
    ));
    let created = successful_acp_response(&mut client, 2, "session/new");
    let session = created["result"]["sessionId"].as_str().expect("session id").to_owned();
    wait_until("the fixture to list tools", &[client.watch()], || {
        transcript(&log).iter().any(|frame| frame["method"] == "tools/list")
    });
    wait_until("the product to send a session/update", &[client.watch()], || {
        client
            .observed
            .lock()
            .unwrap()
            .iter()
            .any(|frame| frame["method"] == "session/update" && frame["params"]["sessionId"] == session)
    });
    eprintln!("ACP live: initialize, native runtime MCP discovery, and session/update received");
    let before_prompt = client.observed.lock().unwrap().len();
    client.send(&request(3, "session/prompt", json!({"sessionId":session, "prompt":[{"type":"text","text":"Reply with exactly ACP-wire-ready. Do not call tools."}]})));
    let prompted = successful_acp_response(&mut client, 3, "session/prompt");
    assert_eq!(prompted["result"]["stopReason"], "end_turn");
    assert!(
        agent_text(&client, &session, before_prompt).contains("ACP-wire-ready"),
        "real Gateway prompt did not produce the requested marker"
    );
    eprintln!("ACP live: real Gateway prompt completed and text notification received");
    client.send(&request(4, "session/list", json!({})));
    let listed = successful_acp_response(&mut client, 4, "session/list");
    assert!(
        listed["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["sessionId"] == session),
        "saved session is missing from the session list"
    );
    let before_reload = client.observed.lock().unwrap().len();
    client.send(&request(
        5,
        "session/load",
        json!({"sessionId":session,"cwd":scratch.0,"mcpServers":servers}),
    ));
    successful_acp_response(&mut client, 5, "session/load");
    assert!(
        agent_text(&client, &session, before_reload).contains("ACP-wire-ready"),
        "saved session load did not replay the actual Gateway answer"
    );
    assert!(
        transcript(&log)
            .iter()
            .filter(|frame| frame["method"] == "tools/list")
            .count()
            >= 2
    );
    eprintln!("ACP live: saved-session replay and native runtime MCP reinstallation confirmed");
    client.send(&request(6, "session/prompt", json!({"sessionId":session,"prompt":[{"type":"text","text":"Count upwards to one thousand. Do not call tools."}]})));
    client.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}));
    let cancelled = successful_acp_response(&mut client, 6, "session/cancel");
    assert_eq!(cancelled["result"]["stopReason"], "cancelled");
    eprintln!("ACP live: session/cancel answered the real prompt with stopReason=cancelled");
    client.send(&request(7, "session/close", json!({"sessionId":session})));
    successful_acp_response(&mut client, 7, "session/close");
    #[cfg(unix)]
    wait_until("the product to reap the fixture children", &[client.watch()], || {
        fixture_children_are_reaped(&log)
    });
    #[cfg(not(unix))]
    wait_until("the stdio fixture to see EOF", &[client.watch()], || {
        transcript(&log).iter().any(|frame| frame["fixture"] == "stdio-eof")
    });
    client.exit_after_eof();
    assert!(!scratch.0.join(".trogonai-agent").join("chatgpt-auth.json").exists());
    eprintln!("ACP live: session close reaped the MCP child, ACP stdin EOF exited cleanly");
    eprintln!("ACP live: dedicated profile, saved session, and MCP transcript retained");
    eprintln!(
        "ACP gaps: browser consent, permission approval, and provider-driven MCP tool execution were not exercised"
    );
}

#[test]
#[cfg(unix)]
#[ignore = "requires TROGONAI_AGENT_LIVE_ACP_ECHO_APPROVED=1, approved Gateway key and retained HOME/workspace"]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn approved_live_acp_permission_approves_exact_echo_and_preserves_reload() {
    assert_eq!(
        std::env::var("TROGONAI_AGENT_LIVE_ACP_ECHO_APPROVED").as_deref(),
        Ok("1")
    );
    let key = std::env::var("AI_GATEWAY_API_KEY")
        .ok()
        .filter(|key| !key.is_empty())
        .expect("inject the approved Gateway key through environment only");
    let home = Scratch::retained_acp_home();
    let workspace = retained_echo_workspace();
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    prepare_echo_permissions(&home.0, &workspace, stamp);
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|path| path.join("python3"))
        .find(|path| path.is_file())
        .expect("the credential-free fixture runtime is on PATH");
    let log = home.0.join(format!("acp-echo-wire-{stamp}.internal.trogonai.md"));
    let evidence = home.0.join(format!("acp-echo-events-{stamp}.internal.trogonai.md"));
    let servers = json!([{"name":"wire","command":python,"args":[fixture(),"stdio-echo",log],"env":[]}]);
    let launch = || {
        let mut command = acp_command(&home);
        command
            .current_dir(&workspace)
            .env("AI_GATEWAY_API_KEY", &key)
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_HOME");
        Peer::spawn(&mut command)
    };
    let mut client = launch();
    assert!(initialize_acp(&mut client, HANG_GUARD).get("error").is_none());
    client.send(&request(
        2,
        "session/new",
        json!({"cwd":workspace,"mcpServers":servers}),
    ));
    let created = successful_acp_response(&mut client, 2, "session/new");
    let session = SessionId::new(created["result"]["sessionId"].as_str().unwrap()).unwrap();
    client.echo_approval = Some(EchoApproval {
        session: session.clone(),
        tool: ToolName::new("mcp_wire_echo_0").unwrap(),
        transcript: log.clone(),
        approved: None,
    });
    let before = client.observed.lock().unwrap().len();
    client.send(&request(3,"session/prompt",json!({"sessionId":session.as_str(),"prompt":[{"type":"text","text":"Use capability_search to find mcp_wire_echo_0 on server wire. Use mcp_select_tool if selection is needed, then execute mcp_wire_echo_0 exactly once with the empty JSON object {}. It is a harmless read-only fixture and I approve only that call once. Do not use any other tools or commands. After the tool returns wire-call-confirmed, reply with exactly TROGONAI_ACP_ECHO_OK."}]})));
    let prompted = successful_acp_response(&mut client, 3, "approved echo prompt");
    let approval = client.echo_approval.as_ref().unwrap().approved.as_ref();
    let frames = client.observed.lock().unwrap().clone();
    let tool_frames: Vec<_> = frames[before..]
        .iter()
        .filter(|frame| {
            frame["method"] == "session/request_permission"
                || (frame["method"] == "session/update"
                    && frame["params"]["update"]["sessionUpdate"]
                        .as_str()
                        .is_some_and(|kind| kind.starts_with("tool_call")))
        })
        .cloned()
        .collect();
    private_json(
        &evidence,
        &json!({"approvalObserved":approval.is_some(),"refusedCallbacks":client.refused_callbacks,"toolFrames":tool_frames,"agentReply":agent_text(&client,session.as_str(),before),"markerReceived":agent_text(&client,session.as_str(),before).contains("TROGONAI_ACP_ECHO_OK")}),
    );
    assert_eq!(prompted["result"]["stopReason"], "end_turn");
    assert_eq!(client.refused_callbacks, 0, "unexpected client callbacks were refused");
    let approved = approval.expect("actual Gateway tool call must request and receive approval");
    let statuses: Vec<_> = frames[before..]
        .iter()
        .filter(|frame| {
            frame["method"] == "session/update"
                && frame["params"]["sessionId"] == session.as_str()
                && frame["params"]["update"]["toolCallId"] == approved.as_str()
        })
        .filter_map(|frame| frame["params"]["update"]["status"].as_str())
        .collect();
    assert!(statuses.starts_with(&["pending"]));
    assert!(statuses.contains(&"in_progress"));
    assert_eq!(statuses.last(), Some(&"completed"));
    let calls: Vec<_> = transcript(&log)
        .into_iter()
        .filter(|frame| frame["method"] == "tools/call")
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["params"]["name"], "echo_0");
    assert_eq!(calls[0]["params"]["arguments"], json!({}));
    assert!(agent_text(&client, session.as_str(), before).contains("TROGONAI_ACP_ECHO_OK"));
    eprintln!(
        "ACP live: correlated permission, pending/in_progress/completed, exact MCP echo and real model marker confirmed"
    );
    client.echo_approval = None;
    client.send(&request(4, "session/close", json!({"sessionId":session.as_str()})));
    successful_acp_response(&mut client, 4, "session/close");
    wait_until("the product to reap the fixture children", &[client.watch()], || {
        fixture_children_are_reaped(&log)
    });
    client.exit_after_eof();
    let mut restored = launch();
    assert!(initialize_acp(&mut restored, HANG_GUARD).get("error").is_none());
    let before_reload = restored.observed.lock().unwrap().len();
    restored.send(&request(
        2,
        "session/load",
        json!({"sessionId":session.as_str(),"cwd":workspace,"mcpServers":servers}),
    ));
    successful_acp_response(&mut restored, 2, "session/load after process restart");
    assert!(agent_text(&restored, session.as_str(), before_reload).contains("TROGONAI_ACP_ECHO_OK"));
    assert!(
        transcript(&log)
            .iter()
            .filter(|frame| frame["method"] == "tools/list")
            .count()
            >= 2
    );
    assert_eq!(
        transcript(&log)
            .iter()
            .filter(|frame| frame["method"] == "tools/call")
            .count(),
        1
    );
    restored.send(&request(3, "session/close", json!({"sessionId":session.as_str()})));
    successful_acp_response(&mut restored, 3, "restored session/close");
    wait_until("the product to reap the fixture children", &[restored.watch()], || {
        fixture_children_are_reaped(&log)
    });
    restored.exit_after_eof();
    eprintln!(
        "ACP live: real approved tool session replayed after process restart; both MCP children and ACP processes shut down"
    );
    eprintln!("ACP live: profile, empty workspace, session and correlated event/wire evidence retained");
}

#[cfg(unix)]
#[derive(Clone)]
enum ShellApprovalAcpInput {
    Exact(Value),
    Input(String),
    Keys {
        chars: Option<&'static str>,
        keys: &'static [&'static str],
    },
    Stop,
}

#[cfg(unix)]
#[derive(Clone)]
struct ShellApprovalAcpCall {
    id: &'static str,
    input: ShellApprovalAcpInput,
}

#[cfg(unix)]
impl ShellApprovalAcpCall {
    /// `shell_session` for a step that names a field only it takes, `shell` otherwise.
    fn tool_name(&self, request: &Value) -> &'static str {
        let arguments = self.arguments(request);
        let interactive = arguments.as_object().is_some_and(|object| {
            ["tty", "chars", "keys", "shell", "reload", "profile"]
                .iter()
                .any(|field| object.contains_key(*field))
        });
        if interactive { "shell_session" } else { "shell" }
    }

    fn arguments(&self, request: &Value) -> Value {
        if let ShellApprovalAcpInput::Exact(arguments) = &self.input {
            return arguments.clone();
        }
        let session = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "tool")
            .filter_map(|message| message["content"].as_str())
            .filter_map(|text| serde_json::from_str::<Value>(text).ok())
            .find_map(|result| result["session_id"].as_str().map(str::to_owned))
            .expect("a previous actual shell result supplies the owned handle");
        match &self.input {
            ShellApprovalAcpInput::Input(chars) => {
                json!({"action":"interact","session_id":session,"chars":chars,"yield_time_ms":1000})
            }
            ShellApprovalAcpInput::Keys { chars, keys } => {
                let mut arguments = json!({"action":"interact","session_id":session,"keys":keys,"yield_time_ms":1000});
                if let Some(chars) = chars {
                    arguments["chars"] = json!(chars);
                }
                arguments
            }
            ShellApprovalAcpInput::Stop => {
                json!({"action":"stop","session_id":session,"force":true})
            }
            ShellApprovalAcpInput::Exact(_) => unreachable!(),
        }
    }
}

#[cfg(unix)]
impl ProtocolModel {
    fn shell_approval(calls: Vec<ShellApprovalAcpCall>) -> Self {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let thread = std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let (mut connection, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("shell provider accept: {error}"),
                };
                connection.set_nonblocking(false).unwrap();
                let headers = read_request_head(&mut connection, &stop);
                if headers.is_empty() {
                    continue;
                }
                let headers = String::from_utf8(headers).unwrap();
                assert!(headers.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
                assert!(!headers.to_ascii_lowercase().contains("authorization:"));
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap();
                assert!(length < 4 * 1024 * 1024);
                let mut bytes = vec![0; length];
                connection.read_exact(&mut bytes).unwrap();
                let request: Value = serde_json::from_slice(&bytes).unwrap();
                recorded.lock().unwrap().push(request.clone());
                let (delta, finish) = if request["max_tokens"] == 128 {
                    (json!({"content":"Shell approval fixture"}), "stop")
                } else {
                    let messages = request["messages"].as_array().unwrap();
                    let user =
                        messages.iter().rev().find(|message| message["role"] == "user").unwrap()["content"].to_string();
                    let call = calls
                        .iter()
                        .find(|call| user.contains(call.id))
                        .expect("the controlled prompt names an announced shell step");
                    let answered = messages
                        .iter()
                        .rev()
                        .take_while(|message| message["role"] != "user")
                        .any(|message| message["role"] == "tool" && message["tool_call_id"] == call.id);
                    if answered {
                        (json!({"content":format!("TROGONAI_ACP_SHELL_DONE {}",call.id)}), "stop")
                    } else {
                        model_call(call.id, call.tool_name(&request), call.arguments(&request))
                    }
                };
                let body = format!(
                    "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                    json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]})
                );
                write!(connection,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        Self {
            url,
            requests,
            stopped,
            thread: Some(thread),
        }
    }
}

#[cfg(unix)]
struct ShellApprovalAcpProcess {
    pid: String,
    token: trogonai_harness_types::process_token::ProcessInstanceToken,
}

#[cfg(unix)]
impl ShellApprovalAcpProcess {
    fn capture(pid: String) -> Self {
        let token = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
            trogonai_harness_host::Tracer::disabled(),
        )
        .capture_token(&pid)
        .expect("the fixture owns a live exact process");
        Self { pid, token }
    }

    fn state(&self) -> trogonai_harness_types::process_token::TokenMatch {
        trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
            trogonai_harness_host::Tracer::disabled(),
        )
        .match_token(&self.pid, &self.token)
    }
}

#[cfg(unix)]
impl Drop for ShellApprovalAcpProcess {
    fn drop(&mut self) {
        if self.state() == trogonai_harness_types::process_token::TokenMatch::Matched {
            let _ = trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
                trogonai_harness_host::Tracer::disabled(),
            )
            .signal_process(&self.pid, &self.token);
        }
    }
}

#[cfg(unix)]
struct ShellApprovalAcp {
    peer: Peer,
    processes: Vec<ShellApprovalAcpProcess>,
    home: Scratch,
    model: ProtocolModel,
    calls: Vec<ShellApprovalAcpCall>,
    session: String,
    workspace: PathBuf,
}

#[cfg(unix)]
impl ShellApprovalAcp {
    fn home(label: &str) -> Scratch {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(4).unwrap();
        let home = root
            .join(".trogonai/analysis/shell-approval-state-2026-10-17/profiles")
            .join(format!(
                "{label}-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
            ));
        std::fs::create_dir_all(home.join("workspace/kept")).unwrap();
        Scratch(home.canonicalize().unwrap(), Retention::Preserved)
    }

    fn new(home: Scratch, calls: Vec<ShellApprovalAcpCall>) -> Self {
        let model = ProtocolModel::shell_approval(calls.clone());
        private_modes::create_private_dir_all(home.0.join(".trogonai-agent")).unwrap();
        private_json(
            &home.0.join(".trogonai-agent/settings.json"),
            &json!({
                "provider":"wire","models":{"wire":"wire/model"},"context":false,
                "session_titles":false,"permission_mode":"ask",
                "providers":{"wire":{"protocol":"openai-chat-completions","base_url":model.url,
                    "auth":{"type":"none"},"tool_choice_mode":"send",
                    "model_metadata":{"wire/model":{"context_window":65536,"max_output_tokens":4096,"supports_tool_use":true}}}}
            }),
        );
        let mut command = controlled_acp_command(&home);
        command.env("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS", "500");
        let mut peer = Peer::spawn(&mut command);
        assert!(initialize_acp(&mut peer, HANG_GUARD).get("error").is_none());
        let workspace = home.0.join("workspace").canonicalize().unwrap();
        peer.send(&request(2, "session/new", json!({"cwd":workspace,"mcpServers":[]})));
        let created = peer.response_with_timeout(2, HANG_GUARD);
        assert!(created.get("error").is_none(), "{created}");
        let session = created["result"]["sessionId"].as_str().unwrap().to_owned();
        Self {
            peer,
            processes: Vec::new(),
            home,
            model,
            calls,
            session,
            workspace,
        }
    }

    fn prompt(&mut self, id: u64, call: &str) {
        self.peer.send(&request(
            id,
            "session/prompt",
            json!({"sessionId":self.session,
            "prompt":[{"type":"text","text":format!("Execute exactly the controlled step {call}.")}]}),
        ));
    }

    fn permission(&mut self, prompt: u64, call: &str) -> Value {
        let deadline = Instant::now() + HANG_GUARD;
        loop {
            let frame = self
                .peer
                .frame_by(deadline, "the registered shell offered its actual permission callback");
            assert!(
                !(frame["id"] == prompt && frame.get("method").is_none()),
                "prompt ended before permission: {frame}"
            );
            if frame["method"] == "session/request_permission" {
                assert_eq!(frame["params"]["sessionId"], self.session);
                assert_eq!(frame["params"]["toolCall"]["toolCallId"], call);
                assert_eq!(frame["params"]["toolCall"]["status"], "pending");
                let actual_request = self
                    .model
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .rev()
                    .find(|request| request["tools"].is_array())
                    .cloned()
                    .expect("the actual provider request precedes its permission callback");
                let expected = self.calls.iter().find(|expected| expected.id == call).unwrap();
                assert_eq!(
                    frame["params"]["toolCall"]["rawInput"],
                    expected.arguments(&actual_request)
                );
                let observed = self.peer.observed.lock().unwrap();
                assert!(
                    observed.iter().any(|seen| seen["method"] == "session/update"
                        && seen["params"]["sessionId"] == self.session
                        && seen["params"]["update"]["toolCallId"] == call
                        && seen["params"]["update"]["name"] == expected.tool_name(&actual_request)
                        && seen["params"]["update"]["status"] == "pending"
                        && seen["params"]["update"]["rawInput"] == frame["params"]["toolCall"]["rawInput"]),
                    "{observed:?}"
                );
                return frame;
            }
            assert!(
                frame.get("method").is_none() || frame.get("id").is_none(),
                "unexpected callback: {frame}"
            );
        }
    }

    fn answer(&mut self, permission: &Value, kind: &str) {
        let choices: Vec<_> = permission["params"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|option| option["kind"] == kind)
            .collect();
        assert_eq!(choices.len(), 1, "the actual callback offers one {kind} choice");
        let option = choices[0]["optionId"].as_str().filter(|id| !id.is_empty()).unwrap();
        self.peer.send(&json!({"jsonrpc":"2.0","id":permission["id"],
            "result":{"outcome":{"outcome":"selected","optionId":option}}}));
    }

    fn finished(&mut self, id: u64, cancelled: bool) {
        let deadline = Instant::now() + HANG_GUARD;
        loop {
            let frame = self.peer.frame_by(deadline, "ACP settled the exact prompt");
            if frame["id"] == id && frame.get("method").is_none() {
                assert!(frame.get("error").is_none(), "{frame}");
                assert_eq!(
                    frame["result"]["stopReason"],
                    if cancelled { "cancelled" } else { "end_turn" },
                    "{frame}"
                );
                return;
            }
            assert!(
                frame.get("id").is_none() || frame.get("method").is_none(),
                "unexpected callback after decision: {frame}"
            );
        }
    }

    fn result(&self, call: &str) -> String {
        let requests = self.model.requests.lock().unwrap();
        requests
            .iter()
            .rev()
            .filter_map(|request| request["messages"].as_array())
            .flat_map(|messages| messages.iter().rev())
            .find(|message| message["role"] == "tool" && message["tool_call_id"] == call)
            .and_then(|message| message["content"].as_str())
            .expect("the model receives the correlated actual tool result")
            .to_owned()
    }

    fn approved(&mut self, id: u64, call: &str) -> Value {
        self.prompt(id, call);
        let permission = self.permission(id, call);
        self.answer(&permission, "allow_once");
        self.finished(id, false);
        serde_json::from_str(&self.result(call)).expect("an approved shell result is JSON")
    }

    fn no_effect_pending(&self, call: &str, path: &Path) {
        std::thread::sleep(Duration::from_millis(150));
        assert!(!path.exists(), "pending approval must not execute {call}");
        assert!(
            !self
                .peer
                .observed
                .lock()
                .unwrap()
                .iter()
                .any(|frame| frame["method"] == "session/update"
                    && frame["params"]["sessionId"] == self.session
                    && frame["params"]["update"]["toolCallId"] == call
                    && frame["params"]["update"]["status"] == "in_progress")
        );
    }

    fn denied(&self, call: &str) {
        let result = self.result(call);
        assert!(trogonai_harness_contracts::is_permission_denied(&result), "{result}");
        assert_eq!(
            trogonai_harness_contracts::permission_denial_reason(&result),
            Some(trogonai_harness_contracts::ToolPermissionDenialReason::UserDenied)
        );
    }

    fn retain_tty_processes(&mut self) {
        let pid_file = self.home.0.join("tty.pid.internal.trogonai.md");
        wait_until("the product to write the tty pid file", &[self.peer.watch()], || {
            pid_file.exists()
        });
        let pid = std::fs::read_to_string(pid_file).unwrap().trim().to_owned();
        self.processes.push(ShellApprovalAcpProcess::capture(pid));
        let host_file = self.home.0.join(".trogonai-agent/terminal-host/host.json");
        wait_until(
            "the product to write the terminal host file",
            &[self.peer.watch()],
            || host_file.exists(),
        );
        let host: Value = serde_json::from_slice(&std::fs::read(host_file).unwrap()).unwrap();
        self.processes.push(ShellApprovalAcpProcess::capture(
            host["pid"].as_str().unwrap().to_owned(),
        ));
        assert_ne!(self.processes[0].pid, self.processes[1].pid);
        assert_ne!(self.processes[0].pid, self.peer.child.id().to_string());
    }

    fn shell_still_live(&self) {
        assert_eq!(
            self.processes[0].state(),
            trogonai_harness_types::process_token::TokenMatch::Matched
        );
    }

    fn close(&mut self) {
        self.peer
            .send(&request(900, "session/close", json!({"sessionId":self.session})));
        let closed = self.peer.response_with_timeout(900, HANG_GUARD);
        assert!(closed.get("error").is_none(), "{closed}");
        self.peer.exit_after_eof();
        for process in &self.processes {
            wait_until("the shell process to end", &[], || {
                process.state() == trogonai_harness_types::process_token::TokenMatch::Missing
            });
        }
    }
}

#[cfg(unix)]
impl Drop for ShellApprovalAcp {
    fn drop(&mut self) {
        let frames = self
            .peer
            .observed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = std::fs::write(
            self.home.0.join("acp-frames.internal.trogonai.md"),
            serde_json::to_vec_pretty(&*frames).unwrap(),
        );
        let requests = self
            .model
            .requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = std::fs::write(
            self.home.0.join("provider-requests.internal.trogonai.md"),
            serde_json::to_vec_pretty(&*requests).unwrap(),
        );
    }
}

#[test]
#[cfg(unix)]
fn persistent_shell_approval_acp_tty_state_survives_refusal_dismissal_and_prompt_cancel() {
    let home = ShellApprovalAcp::home("tty");
    let denied = home.0.join("denied.internal.trogonai.md");
    let dismissed = home.0.join("dismissed.internal.trogonai.md");
    let cancelled = home.0.join("cancelled.internal.trogonai.md");
    let approved = home.0.join("approved-state.internal.trogonai.md");
    let quote = |path: &Path| trogonai_harness_permissions::shell_invocation::shell_word(path.to_str().unwrap());
    let mutation = |path: &Path| {
        format!(
            "printf attempted > {}; cd /; export TROGONAI_ACP_STATE=broken; unalias acp_state_alias\n",
            quote(path)
        )
    };
    let start = "shopt -s expand_aliases; cd kept; export TROGONAI_ACP_STATE=preserved; alias acp_state_alias='echo alias:preserved'; printf '%s\\n' \"$$\" > \"$HOME/tty.pid.internal.trogonai.md\"; printf 'TROGONAI_ACP_TTY_READY\\n'; while IFS= read -r line; do eval \"$line\"; done";
    let probe = format!(
        "{{ printf 'pid:%s\\n' \"$$\"; pwd -P; printf 'env:%s\\n' \"$TROGONAI_ACP_STATE\"; acp_state_alias; }} > {}; printf 'TROGONAI_ACP_STATE_PROBED\\n'\n",
        quote(&approved)
    );
    let mut journey = ShellApprovalAcp::new(
        home,
        vec![
            ShellApprovalAcpCall {
                id: "acp-tty-start",
                input: ShellApprovalAcpInput::Exact(
                    json!({"action":"run","tty":true,"shell":{"kind":"executable","path":"/bin/bash","clean_start":true},"yield_time_ms":1000,"command":start}),
                ),
            },
            ShellApprovalAcpCall {
                id: "acp-tty-denied",
                input: ShellApprovalAcpInput::Input(mutation(&denied)),
            },
            ShellApprovalAcpCall {
                id: "acp-tty-dismissed",
                input: ShellApprovalAcpInput::Input(mutation(&dismissed)),
            },
            ShellApprovalAcpCall {
                id: "acp-tty-cancelled",
                input: ShellApprovalAcpInput::Input(mutation(&cancelled)),
            },
            ShellApprovalAcpCall {
                id: "acp-tty-probe",
                input: ShellApprovalAcpInput::Input(probe),
            },
            ShellApprovalAcpCall {
                id: "acp-tty-stop",
                input: ShellApprovalAcpInput::Stop,
            },
        ],
    );
    let started = journey.approved(3, "acp-tty-start");
    assert_eq!(started["state"], "running", "{started}");
    assert_eq!(started["backend"], "tty", "{started}");
    assert_eq!(started["persistence"], "session", "{started}");
    let handle = started["session_id"].as_str().unwrap().to_owned();
    journey.retain_tty_processes();
    for (id, call, path, dismiss) in [
        (4, "acp-tty-denied", &denied, false),
        (5, "acp-tty-dismissed", &dismissed, true),
    ] {
        journey.prompt(id, call);
        let permission = journey.permission(id, call);
        assert_eq!(permission["params"]["toolCall"]["rawInput"]["session_id"], handle);
        journey.no_effect_pending(call, path);
        journey.shell_still_live();
        if dismiss {
            journey
                .peer
                .send(&json!({"jsonrpc":"2.0","id":permission["id"],"result":{"outcome":{"outcome":"cancelled"}}}));
        } else {
            journey.answer(&permission, "reject_once");
        }
        journey.finished(id, false);
        journey.denied(call);
        assert!(!path.exists());
        journey.shell_still_live();
    }
    journey.prompt(6, "acp-tty-cancelled");
    let permission = journey.permission(6, "acp-tty-cancelled");
    assert_eq!(permission["params"]["toolCall"]["rawInput"]["session_id"], handle);
    journey.no_effect_pending("acp-tty-cancelled", &cancelled);
    journey
        .peer
        .send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":journey.session}}));
    journey.finished(6, true);
    assert!(!cancelled.exists());
    journey.shell_still_live();
    journey.prompt(7, "acp-tty-probe");
    let permission = journey.permission(7, "acp-tty-probe");
    assert_eq!(permission["params"]["toolCall"]["rawInput"]["session_id"], handle);
    journey.no_effect_pending("acp-tty-probe", &approved);
    journey.answer(&permission, "allow_once");
    journey.finished(7, false);
    let probe: Value = serde_json::from_str(&journey.result("acp-tty-probe")).unwrap();
    assert_eq!(probe["session_id"], handle, "{probe}");
    assert_eq!(probe["state"], "running", "{probe}");
    assert_eq!(
        std::fs::read_to_string(&approved).unwrap(),
        format!(
            "pid:{}\n{}\nenv:preserved\nalias:preserved\n",
            journey.processes[0].pid,
            journey.workspace.join("kept").display()
        )
    );
    journey.shell_still_live();
    let stopped = journey.approved(8, "acp-tty-stop");
    assert_eq!(stopped["session_id"], handle, "{stopped}");
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    wait_until("the stopped tty process to end", &[], || {
        journey.processes[0].state() == trogonai_harness_types::process_token::TokenMatch::Missing
    });
    journey.close();
    for path in [denied, dismissed, cancelled] {
        assert!(!path.exists());
    }
}

#[test]
#[cfg(unix)]
fn persistent_shell_approval_acp_named_keys_reach_the_program_and_ctrl_c_interrupts_it() {
    let home = ShellApprovalAcp::home("named-keys");
    let file = |name: &str| home.0.join(format!("{name}.internal.trogonai.md"));
    let (received, running, status) = (file("received"), file("running"), file("status"));
    // Reports the bytes it reads in application cursor-key mode, then runs a child until Ctrl-C.
    let start = r#"file() { printf '%s/%s.internal.trogonai.md' "$HOME" "$1"; }
trap : INT
stty raw -echo
printf '%s\n' "$$" > "$(file tty.pid)"
printf '\033[?1hTROGONAI_ACP_TTY_READY\r\n'
head -c 11 | od -An -v -tx1 > "$(file received.part)"
stty sane
mv "$(file received.part)" "$(file received)"
RUNNING="$(file running)" bash -c 'trap "exit 130" INT; : > "$RUNNING"; while :; do sleep 0.1; done'
printf '%s' "$?" > "$(file status.part)"
mv "$(file status.part)" "$(file status)"
while :; do sleep 1; done"#;
    let mut journey = ShellApprovalAcp::new(
        home,
        vec![
            ShellApprovalAcpCall {
                id: "acp-keys-start",
                input: ShellApprovalAcpInput::Exact(
                    json!({"action":"run","tty":true,"shell":{"kind":"executable","path":"/bin/bash","clean_start":true},"yield_time_ms":1000,"command":start}),
                ),
            },
            ShellApprovalAcpCall {
                id: "acp-keys-press",
                input: ShellApprovalAcpInput::Keys {
                    chars: Some("go"),
                    keys: &["down", "up", "tab", "enter", "esc"],
                },
            },
            ShellApprovalAcpCall {
                id: "acp-keys-interrupt",
                input: ShellApprovalAcpInput::Keys {
                    chars: None,
                    keys: &["ctrl-c"],
                },
            },
            ShellApprovalAcpCall {
                id: "acp-keys-stop",
                input: ShellApprovalAcpInput::Stop,
            },
        ],
    );
    let started = journey.approved(3, "acp-keys-start");
    assert_eq!(started["state"], "running", "{started}");
    journey.retain_tty_processes();

    journey.approved(4, "acp-keys-press");
    wait_until("the program to report the keys", &[journey.peer.watch()], || {
        received.exists()
    });
    let bytes = std::fs::read_to_string(&received).unwrap();
    assert_eq!(
        bytes.split_whitespace().collect::<Vec<_>>().join(" "),
        "67 6f 1b 4f 42 1b 4f 41 09 0d 1b"
    );

    wait_until("the child to run", &[journey.peer.watch()], || running.exists());
    assert!(!status.exists());
    // `approved` waits for a permission request, so a key press with no chars is asked about too.
    journey.approved(5, "acp-keys-interrupt");
    wait_until("Ctrl-C to end the child", &[journey.peer.watch()], || status.exists());
    assert_eq!(std::fs::read_to_string(&status).unwrap(), "130");
    journey.shell_still_live();

    let stopped = journey.approved(6, "acp-keys-stop");
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    journey.close();
}

#[test]
#[cfg(unix)]
fn persistent_shell_approval_acp_captured_user_startup_baseline_survives_denial() {
    let home = ShellApprovalAcp::home("captured-user");
    let first_effect = home.0.join("first.internal.trogonai.md");
    let denied = home.0.join("denied.internal.trogonai.md");
    let approved = home.0.join("approved.internal.trogonai.md");
    let counter = home.0.join("startup-runs.internal.trogonai.md");
    let startup =
        "export TROGONAI_ACP_CAPTURED=seed\nprintf 'startup\\n' >> \"$HOME/startup-runs.internal.trogonai.md\"\n";
    for file in [".bash_profile", ".zshrc"] {
        std::fs::write(home.0.join(file), startup).unwrap();
    }
    let word = |path: &Path| trogonai_harness_permissions::shell_invocation::shell_word(path.to_str().unwrap());
    let run =
        |command: String| ShellApprovalAcpInput::Exact(json!({"action":"run","command":command,"yield_time_ms":1000}));
    let mut journey = ShellApprovalAcp::new(
        home,
        vec![
            ShellApprovalAcpCall {
                id: "acp-capture-first",
                input: run(format!(
                    "printf 'seed:%s\\n' \"$TROGONAI_ACP_CAPTURED\"; export TROGONAI_ACP_CAPTURED=changed; alias acp_capture_alias=':'; cd /; pwd -P; printf 'env:%s\\n' \"$TROGONAI_ACP_CAPTURED\"; alias acp_capture_alias >/dev/null && printf 'alias:present\\n'; printf first > {}",
                    word(&first_effect)
                )),
            },
            ShellApprovalAcpCall {
                id: "acp-capture-denied",
                input: run(format!(
                    "export TROGONAI_ACP_CAPTURED=broken; printf attempted > {}",
                    word(&denied)
                )),
            },
            ShellApprovalAcpCall {
                id: "acp-capture-check",
                input: run(format!(
                    "pwd -P; printf 'seed:%s\\n' \"$TROGONAI_ACP_CAPTURED\"; if alias acp_capture_alias >/dev/null 2>&1; then printf 'alias:present\\n'; else printf 'alias:absent\\n'; fi; printf approved > {}",
                    word(&approved)
                )),
            },
        ],
    );
    journey.prompt(3, "acp-capture-first");
    let permission = journey.permission(3, "acp-capture-first");
    journey.no_effect_pending("acp-capture-first", &first_effect);
    assert!(!counter.exists(), "pending approval must not capture startup");
    journey.answer(&permission, "allow_once");
    journey.finished(3, false);
    let first: Value = serde_json::from_str(&journey.result("acp-capture-first")).unwrap();
    assert_eq!(first["state"], "completed", "{first}");
    assert_eq!(first["exit_code"], 0, "{first}");
    assert!(first.get("session_id").is_none(), "{first}");
    assert!(first.get("backend").is_none(), "{first}");
    assert!(first.get("persistence").is_none(), "{first}");
    assert_eq!(
        first["output_delta"], "seed:seed\n/\nenv:changed\nalias:present\n",
        "{first}"
    );
    assert_eq!(std::fs::read_to_string(&first_effect).unwrap(), "first");
    journey.prompt(4, "acp-capture-denied");
    let permission = journey.permission(4, "acp-capture-denied");
    journey.no_effect_pending("acp-capture-denied", &denied);
    journey.answer(&permission, "reject_once");
    journey.finished(4, false);
    journey.denied("acp-capture-denied");
    assert!(!denied.exists());
    let checked = journey.approved(5, "acp-capture-check");
    assert_eq!(checked["state"], "completed", "{checked}");
    assert_eq!(checked["exit_code"], 0, "{checked}");
    assert_eq!(
        checked["output_delta"],
        format!("{}\nseed:seed\nalias:absent\n", journey.workspace.display()),
        "{checked}"
    );
    assert_eq!(std::fs::read_to_string(&approved).unwrap(), "approved");
    assert_eq!(std::fs::read_to_string(&counter).unwrap(), "startup\n");
    journey.close();
    assert!(!denied.exists());
    assert_eq!(std::fs::read_to_string(&counter).unwrap(), "startup\n");
}

#[cfg(unix)]
#[path = "support/terminal_acceptance.rs"]
mod selected_profile_provider_tests;

#[cfg(unix)]
fn selected_profile_acp_tool_home(with_home: bool) {
    selected_profile_acp_read_home(with_home, None);
}

/// The read tool components `mise run harness:components` builds, when it has.
#[cfg(unix)]
fn built_tool_components() -> Option<PathBuf> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components");
    [
        "trogonai-workspace-read-tool.wasm",
        "trogonai-list-files-tool.wasm",
        "trogonai-grep-tool.wasm",
        "trogonai-glob-tool.wasm",
    ]
    .iter()
    .all(|name| directory.join(name).is_file())
    .then_some(directory)
}

/// Reads `~/...` and an absolute workspace path through ACP, from the native
/// tools or, given `components`, from the tool components that directory
/// holds.
#[cfg(unix)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn selected_profile_acp_read_home(with_home: bool, components: Option<&Path>) {
    let bootstrap = Provider::new(Vec::new());
    let fixture = FixtureProfile::new("acp-selected-home", Some(bootstrap.url()), false);
    drop(bootstrap);
    let workspace = fixture.workspace();
    let parent = workspace.join("separate-profile-parent");
    let selected = parent.join("chosen-profile");
    std::fs::create_dir_all(&selected).unwrap();
    std::fs::set_permissions(&selected, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(fixture.home().join("profile-home-marker.txt"), "ACTUAL_HOME_AUTHORITY").unwrap();
    std::fs::write(parent.join("profile-home-marker.txt"), "WRONG_STORAGE_PARENT_AUTHORITY").unwrap();
    let absolute = workspace.join("workspace-marker.txt");
    std::fs::write(&absolute, "WORKSPACE_READ_REMAINS_AVAILABLE").unwrap();
    let model = Provider::with_titles_apart(vec![
        Reply::Tool {
            id: "profile-home-read",
            name: "read_file",
            arguments: json!({"path":"~/profile-home-marker.txt"}),
        },
        Reply::Tool {
            id: "profile-workspace-read",
            name: "read_file",
            arguments: json!({"path":absolute}),
        },
        Reply::Text("ACP profile authority complete"),
    ]);
    let original = std::fs::read(fixture.home().join(".trogonai-agent/settings.json")).unwrap();
    let mut settings: Value = serde_json::from_slice(&original).unwrap();
    settings["providers"]["pty"]["base_url"] = json!(model.url());
    settings["providers"]["pty"]["model_metadata"] = json!({"pty/model":{
        "context_window":65536,"max_output_tokens":4096,"supports_tool_use":true
    }});
    private_json(&selected.join("settings.json"), &settings);
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogonai-agent"));
    command
        .args(["acp", "--model", "pty/model"])
        .env_clear()
        .env("TROGONAI_AGENT_HOME", &selected)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("SHELL", "/bin/sh")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_BENCH", "1")
        .current_dir(&workspace);
    if with_home {
        command.env("HOME", fixture.home());
    }
    let trace = fixture.home().join("tool-component-trace.internal.trogonai.md");
    if let Some(components) = components {
        command
            .env("TROGONAI_AGENT_TOOL_COMPONENTS", components)
            .env("TROGONAI_AGENT_TRACE_LOG", &trace)
            .env("TROGONAI_AGENT_TRACE_SCOPES", "tool_component");
    }
    let mut peer = Peer::spawn(&mut command);
    assert!(initialize_acp(&mut peer, HANG_GUARD).get("error").is_none());
    peer.send(&request(2, "session/new", json!({"cwd":workspace,"mcpServers":[]})));
    let created = successful_acp_response(&mut peer, 2, "profile session/new");
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();
    peer.send(&request(
        3,
        "session/set_mode",
        json!({"sessionId":session,"modeId":"full-access"}),
    ));
    successful_acp_response(&mut peer, 3, "explicit fixture read authority");
    peer.send(&request(
        4,
        "session/prompt",
        json!({"sessionId":session,
        "prompt":[{"type":"text","text":"Read the two controlled fixture paths exactly once."}]}),
    ));
    let completed = successful_acp_response(&mut peer, 4, "selected-profile tool HOME");
    assert_eq!(completed["result"]["stopReason"], "end_turn");
    let requests = model
        .requests()
        .into_iter()
        .filter(|request| request["tools"].is_array())
        .collect::<Vec<_>>();
    assert_eq!(requests.len(), 3);
    let sent = &requests[2];
    let messages = sent["messages"].as_array().unwrap();
    let tool_content = |id: &str| {
        messages
            .iter()
            .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
            .and_then(|message| message["content"].as_str())
            .expect("actual provider receives correlated tool result")
    };
    let home_result = tool_content("profile-home-read");
    assert!(!home_result.contains("WRONG_STORAGE_PARENT_AUTHORITY"), "{home_result}");
    if with_home {
        assert!(home_result.contains("ACTUAL_HOME_AUTHORITY"), "{home_result}");
    } else {
        assert!(!home_result.contains("ACTUAL_HOME_AUTHORITY"));
        assert!(
            peer.observed
                .lock()
                .unwrap()
                .iter()
                .any(|frame| frame["method"] == "session/update"
                    && frame["params"]["update"]["toolCallId"] == "profile-home-read"
                    && frame["params"]["update"]["status"] == "failed")
        );
    }
    assert!(tool_content("profile-workspace-read").contains("WORKSPACE_READ_REMAINS_AVAILABLE"));
    if components.is_some() {
        // The host's own record of which executor answered: the component
        // served the workspace read, and the home read only when there was a
        // home for policy to resolve it against, lent as an external target.
        let trace = std::fs::read_to_string(&trace).unwrap_or_default();
        let served = |id: &str| {
            trace
                .lines()
                .find(|line| line.contains("event=served") && line.contains(&format!("call_id={id} ")))
                .map(str::to_owned)
        };
        assert!(served("profile-workspace-read").is_some(), "{trace}");
        match served("profile-home-read") {
            Some(line) => {
                assert!(with_home, "{line}");
                assert!(line.contains("external_target=lent "), "{line}");
            }
            None => assert!(!with_home, "{trace}"),
        }
    }
    assert_eq!(
        std::fs::read(fixture.home().join(".trogonai-agent/settings.json")).unwrap(),
        original
    );
    peer.exit_after_eof();
}

#[test]
#[cfg(unix)]
fn selected_profile_acp_tool_context_uses_actual_home() {
    selected_profile_acp_tool_home(true);
}

#[test]
#[cfg(unix)]
fn selected_profile_acp_tool_context_has_no_home_when_home_is_absent() {
    selected_profile_acp_tool_home(false);
}

#[test]
#[cfg(unix)]
fn a_selected_read_component_reads_from_the_actual_home() {
    let Some(components) = built_tool_components() else {
        eprintln!("skipping: needs the tool components; run mise run harness:components");
        return;
    };
    selected_profile_acp_read_home(true, Some(&components));
}

#[test]
#[cfg(unix)]
fn a_selected_read_component_reads_no_home_when_home_is_absent() {
    let Some(components) = built_tool_components() else {
        eprintln!("skipping: needs the tool components; run mise run harness:components");
        return;
    };
    selected_profile_acp_read_home(false, Some(&components));
}

#[test]
#[cfg(unix)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn selected_profile_acp_spends_no_title_call_on_a_configured_provider_whatever_the_title_settings() {
    // A configured provider has no title model, so even a run that turns
    // session titles on keeps the title taken from the first prompt.
    for (saved, run) in [(true, None), (false, Some(true))] {
        let model = Provider::with_titles_apart(vec![Reply::Text("Controlled title policy response")]);
        let fixture = FixtureProfile::new("acp-title-policy", Some(model.url()), false);
        let mut settings: Value =
            serde_json::from_slice(&std::fs::read(fixture.home().join(".trogonai-agent/settings.json")).unwrap())
                .unwrap();
        settings["session_titles"] = json!(saved);
        settings["providers"]["pty"]["model_metadata"] =
            json!({"pty/model":{"context_window":65536,"max_output_tokens":4096,"supports_tool_use":true}});
        std::fs::remove_file(fixture.home().join(".trogonai-agent/settings.json")).unwrap();
        private_json(&fixture.home().join(".trogonai-agent/settings.json"), &settings);
        let mut command = Command::new(env!("CARGO_BIN_EXE_trogonai-agent"));
        command.args(["acp", "--model", "pty/model"]);
        if let Some(value) = run {
            command.args(["--config", &format!("session_titles={value}")]);
        }
        command
            .env_clear()
            .env("HOME", fixture.home())
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("SHELL", "/bin/sh")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .env("TROGONAI_AGENT_BENCH", "1")
            .current_dir(fixture.workspace());
        let mut peer = Peer::spawn(&mut command);
        assert!(initialize_acp(&mut peer, HANG_GUARD).get("error").is_none());
        peer.send(&request(
            2,
            "session/new",
            json!({"cwd":fixture.workspace(),"mcpServers":[]}),
        ));
        let created = successful_acp_response(&mut peer, 2, "title-policy session/new");
        let session = created["result"]["sessionId"].as_str().unwrap();
        peer.send(&request(
            3,
            "session/prompt",
            json!({"sessionId":session,"prompt":[{"type":"text","text":"Answer the controlled fixture prompt."}]}),
        ));
        successful_acp_response(&mut peer, 3, "title-policy prompt");
        let requests = model.requests();
        // Only the turn, which offers tools; a title request offers none.
        assert_eq!(requests.len(), 1, "saved={saved} run={run:?}");
        assert!(requests[0]["tools"].is_array(), "saved={saved} run={run:?}");
        peer.exit_after_eof();
    }
}

#[cfg(unix)]
#[path = "support/native_mcp_catalogue_cancellation.rs"]
mod native_mcp_catalogue_cancellation_tests;

fn sse_identity(wire: &Wire) -> (String, String) {
    let Client::Sse(connection) = &wire.client else {
        panic!("the idle contract uses the actual legacy SSE connection");
    };
    (
        connection.discovery_url().to_owned(),
        connection.message_endpoint().unwrap().to_owned(),
    )
}

fn sse_probe_status(native: &NativeHttpTransport, endpoint: &str, budget: Duration) -> u16 {
    assert!(!budget.is_zero(), "the endpoint probe has an unexpired budget");
    let body = json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}});
    let request = trogonai_harness_host::HttpRequest::post_json(endpoint, body.to_string())
        .unredirected()
        .header("accept-encoding", "identity");
    let timer = BlockingTimer;
    block_on(async {
        let sent = trogonai_harness_host::HttpTransport::send(native, request);
        let timeout = trogonai_harness_host::Timer::sleep(&timer, budget);
        futures_util::pin_mut!(sent, timeout);
        match futures_util::future::select(sent, timeout).await {
            futures_util::future::Either::Left((response, _)) => {
                response
                    .expect("the existing fixture answers the endpoint probe")
                    .status
            }
            futures_util::future::Either::Right(_) => {
                panic!("the endpoint probe exceeded its remaining budget")
            }
        }
    })
}

fn sse_reconnect(url: &str) -> Wire {
    let clock = SystemClock::new();
    let timer = BlockingTimer;
    let native = NativeHttpTransport::new();
    let deadline = elapsed_millis(&clock).saturating_add(5_000);
    let connection = block_on(sse::Connection::connect(
        PostSeams {
            http: &native,
            clock: &clock,
            timer: &timer,
        },
        sse::ConnectOptions {
            url,
            static_headers: &[],
            initial_max_event_bytes: FRAME_CAP,
            control: sse::Control::until(deadline),
        },
    ))
    .expect("the same live fixture announces a replacement stream");
    let mut wire = Wire {
        client: Client::Sse(Box::new(connection)),
        clock,
        timer,
        native,
        log: PathBuf::new(), // only the HTTP client reads it
        _peer: None,
    };
    let initialized = wire
        .call(1, "initialize", initialize(Transport::Sse), &Notices::default(), None)
        .unwrap();
    assert_eq!(initialized["id"], 1);
    assert_eq!(initialized["result"]["protocolVersion"], "2024-11-05");
    wire.notify("notifications/initialized", json!({}));
    wire
}

#[test]
fn native_legacy_sse_keeps_the_same_initialized_endpoint_and_subscription_after_idle() {
    let scratch = Scratch::new();
    let log = scratch.0.join("sse-idle-contract.jsonl");
    let mut wire = Wire::open(Transport::Sse, &log);
    let identity = sse_identity(&wire);
    let notices = Notices::default();
    let listed = wire.call(2, "tools/list", json!({}), &notices, None).unwrap();
    assert_eq!(listed["id"], 2);
    assert_eq!(listed["result"]["tools"][0]["name"], "echo_0");
    let baseline = wire
        .call(3, "tools/call", json!({"name":"echo_0","arguments":{}}), &notices, None)
        .unwrap();
    assert_eq!(baseline["id"], 3);
    assert_eq!(baseline["result"]["content"][0]["text"], "wire-call-confirmed");
    let subscribed = wire
        .call(4, "resources/subscribe", json!({"uri":"test://note"}), &notices, None)
        .unwrap();
    assert_eq!(subscribed["id"], 4);
    assert!(notices.frames.lock().unwrap().is_empty());
    let before_idle = transcript(&log);
    assert_eq!(
        before_idle
            .iter()
            .filter(|frame| frame["fixture"] == "notification-get")
            .count(),
        1
    );
    assert_eq!(
        before_idle
            .iter()
            .filter(|frame| frame["method"] == "initialize")
            .count(),
        1
    );

    let idle_workload = Duration::from_secs(12);
    let idle_started = Instant::now();
    std::thread::sleep(idle_workload);
    assert!(idle_started.elapsed() >= idle_workload);
    assert_eq!(
        transcript(&log),
        before_idle,
        "the idle workload sends no protocol work"
    );
    assert_eq!(sse_identity(&wire), identity);
    assert!(wire._peer.as_mut().unwrap().child.try_wait().unwrap().is_none());

    let resumed = wire.call(5, "tools/list", json!({}), &notices, None);
    let post_status = sse_probe_status(&wire.native, &identity.1, HANG_GUARD);
    let resumed = resumed.unwrap_or_else(|error| {
        panic!("the same initialized SSE endpoint must answer after quiet idle: error={error}; endpoint={}; probe_status={post_status}", identity.1)
    });
    assert_eq!(post_status, 202);
    assert_eq!(resumed["id"], 5);
    assert_eq!(resumed["result"]["tools"][0]["name"], "echo_0");
    let echoed = wire
        .call(6, "tools/call", json!({"name":"echo_0","arguments":{}}), &notices, None)
        .unwrap();
    assert_eq!(echoed["id"], 6);
    assert_eq!(echoed["result"]["content"][0]["text"], "wire-call-confirmed");
    let stopped = Arc::new(AtomicBool::new(false));
    let retained = Notices {
        frames: Mutex::new(Vec::new()),
        stop: Some(Arc::clone(&stopped)),
    };
    let published = wire
        .call(
            7,
            "tools/call",
            json!({"name":"publish","arguments":{}}),
            &retained,
            None,
        )
        .unwrap();
    assert_eq!(published["id"], 7);
    assert_eq!(published["result"]["content"][0]["text"], "wire-call-1");
    if !stopped.load(Ordering::SeqCst) {
        wire.listen(&retained, &stopped);
    }
    let mut received = notices.frames.lock().unwrap().clone();
    received.extend(retained.frames.lock().unwrap().iter().cloned());
    assert!(stopped.load(Ordering::SeqCst));
    assert_eq!(
        received,
        vec![
            json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}}),
            json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":"test://note"}}),
        ]
    );
    let read = wire
        .call(8, "resources/read", json!({"uri":"test://note"}), &notices, None)
        .unwrap();
    assert_eq!(read["id"], 8);
    assert_eq!(read["result"]["contents"][0]["text"], "wire-note-1");
    assert_eq!(sse_identity(&wire), identity);
    let after_idle = transcript(&log);
    assert_eq!(
        after_idle
            .iter()
            .filter(|frame| frame["fixture"] == "notification-get")
            .count(),
        1
    );
    assert_eq!(
        after_idle
            .iter()
            .filter(|frame| frame["method"] == "initialize")
            .count(),
        1
    );
    for id in 1..=8 {
        assert_eq!(
            after_idle
                .iter()
                .filter(|frame| frame["id"] == id && frame.get("method").is_some())
                .count(),
            1
        );
    }
    let unsubscribed = wire
        .call(9, "resources/unsubscribe", json!({"uri":"test://note"}), &notices, None)
        .unwrap();
    assert_eq!(unsubscribed["id"], 9);
    wire.close();
    drop(wire);
    #[cfg(unix)]
    wait_until("the product to reap the fixture children", &[], || {
        fixture_children_are_reaped(&log)
    });
}

#[test]
fn native_legacy_sse_drops_idle_endpoints_within_wait_and_reconnects_without_reusing_them() {
    let scratch = Scratch::new();
    let log = scratch.0.join("sse-disconnect-contract.jsonl");
    let mut wire = Wire::open(Transport::Sse, &log);
    let owner = wire._peer.take().unwrap();
    let native = NativeHttpTransport::new();
    let mut retired = Vec::new();
    let url = sse_identity(&wire).0;
    for cycle in 0..3 {
        let endpoint = sse_identity(&wire).1;
        assert!(!retired.contains(&endpoint));
        assert_eq!(sse_probe_status(&native, &endpoint, HANG_GUARD), 202);
        wire.close();
        let closed = wire.call(900 + cycle, "tools/list", json!({}), &Notices::default(), None);
        assert!(closed.unwrap_err().contains("closed"));
        let dropped_at = Instant::now();
        drop(wire);
        let cleanup_deadline = dropped_at + WAIT;
        loop {
            let budget = cleanup_deadline.saturating_duration_since(Instant::now());
            assert!(!budget.is_zero(), "the dropped idle endpoint must retire within WAIT");
            match sse_probe_status(&native, &endpoint, budget) {
                404 => break,
                202 => std::thread::sleep(Duration::from_millis(10)),
                status => panic!("unexpected stale-endpoint status {status}"),
            }
        }
        assert!(dropped_at.elapsed() <= WAIT);
        retired.push(endpoint);
        wire = sse_reconnect(&url);
        let notices = Notices::default();
        let listed = wire.call(20 + cycle, "tools/list", json!({}), &notices, None).unwrap();
        assert_eq!(listed["id"], 20 + cycle);
        assert_eq!(listed["result"]["tools"][0]["name"], "echo_0");
        for stale in &retired {
            assert_ne!(sse_identity(&wire).1, *stale);
            assert_eq!(sse_probe_status(&native, stale, HANG_GUARD), 404);
        }
        let echoed = wire
            .call(
                30 + cycle,
                "tools/call",
                json!({"name":"echo_0","arguments":{}}),
                &notices,
                None,
            )
            .unwrap();
        assert_eq!(echoed["id"], 30 + cycle);
        assert_eq!(echoed["result"]["content"][0]["text"], "wire-call-confirmed");
        assert!(notices.frames.lock().unwrap().is_empty());
    }
    assert_eq!(
        transcript(&log)
            .iter()
            .filter(|frame| frame["method"] == "initialize")
            .count(),
        4
    );
    assert!(
        !transcript(&log)
            .iter()
            .any(|frame| { frame["id"].as_u64().is_some_and(|id| (900..903).contains(&id)) })
    );
    wire.close();
    drop(wire);
    drop(owner);
    #[cfg(unix)]
    wait_until("the product to reap the fixture children", &[], || {
        fixture_children_are_reaped(&log)
    });
}

#[test]
fn native_legacy_sse_owner_exit_refuses_old_work_and_a_fresh_fixture_restarts() {
    let scratch = Scratch::new();
    let log = scratch.0.join("sse-owner-exit-contract.jsonl");
    let mut wire = Wire::open(Transport::Sse, &log);
    let identity = sse_identity(&wire);
    wire._peer.as_mut().unwrap().child.kill().unwrap();
    wait_until("the killed fixture to exit", &[], || {
        wire._peer.as_mut().unwrap().child.try_wait().unwrap().is_some()
    });
    let failed_at = Instant::now();
    assert!(
        wire.call(40, "tools/list", json!({}), &Notices::default(), None)
            .is_err()
    );
    assert!(failed_at.elapsed() <= WAIT);
    assert_eq!(sse_identity(&wire), identity);
    assert!(!transcript(&log).iter().any(|frame| frame["id"] == 40));
    drop(wire);
    #[cfg(unix)]
    wait_until("the product to reap the fixture children", &[], || {
        fixture_children_are_reaped(&log)
    });
    let restarted_log = scratch.0.join("sse-fresh-owner-contract.jsonl");
    let mut restarted = Wire::open(Transport::Sse, &restarted_log);
    let listed = restarted
        .call(41, "tools/list", json!({}), &Notices::default(), None)
        .unwrap();
    assert_eq!(listed["id"], 41);
    assert_eq!(listed["result"]["tools"][0]["name"], "echo_0");
    restarted.close();
    drop(restarted);
    #[cfg(unix)]
    wait_until("the product to reap the fixture children", &[], || {
        fixture_children_are_reaped(&restarted_log)
    });
}

/// Runs `wait`, which must panic, and returns its message and how long it took.
fn panic_of(wait: impl FnOnce()) -> (String, Duration) {
    let started = Instant::now();
    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(wait)).expect_err("the wait must fail");
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .expect("panic message");
    (message, started.elapsed())
}

fn exited_peer() -> Peer {
    let mut peer = Peer::spawn(Command::new("python3").arg("-c").arg("pass"));
    peer.child.wait().unwrap();
    let watch = peer.watch();
    wait_until("the reader to see the exit", &[], || watch.0.load(Ordering::SeqCst));
    peer
}

#[test]
fn wait_until_fails_at_once_naming_what_it_waited_for_when_a_watched_peer_exits() {
    let peer = exited_peer();
    let (message, took) = panic_of(|| wait_until("the fixture to show the moon", &[peer.watch()], || false));
    assert!(
        message.contains("a peer exited before the fixture to show the moon"),
        "{message}"
    );
    assert!(took < HANG_GUARD / 4, "failed after {took:?}, not at once");
}

#[test]
fn wait_until_fails_at_once_when_the_fixture_a_wire_talks_to_dies() {
    let scratch = Scratch::new();
    let mut wire = Wire::open(Transport::Sse, &scratch.0.join("wait-until-liveness.jsonl"));
    wire._peer.as_mut().unwrap().child.kill().unwrap();
    let (message, took) = panic_of(|| wait_until("the dead fixture to log request 99", &wire.watch(), || false));
    assert!(
        message.contains("a peer exited before the dead fixture to log request 99"),
        "{message}"
    );
    assert!(took < HANG_GUARD / 4, "failed after {took:?}, not at once");
}

#[test]
fn wait_until_accepts_a_condition_that_became_true_as_the_peer_exited() {
    let peer = exited_peer();
    let mut polls = 0;
    wait_until("the last frame", &[peer.watch()], || {
        polls += 1;
        polls > 1
    });
}

fn sse_post_request_status(native: &NativeHttpTransport, endpoint: &str, request: Value, budget: Duration) -> u16 {
    assert!(!budget.is_zero(), "the stale request has an unexpired budget");
    let request = trogonai_harness_host::HttpRequest::post_json(endpoint, request.to_string())
        .unredirected()
        .header("accept-encoding", "identity");
    let timer = BlockingTimer;
    block_on(async {
        let sent = trogonai_harness_host::HttpTransport::send(native, request);
        let timeout = trogonai_harness_host::Timer::sleep(&timer, budget);
        futures_util::pin_mut!(sent, timeout);
        match futures_util::future::select(sent, timeout).await {
            futures_util::future::Either::Left((response, _)) => {
                response.expect("the actual fixture answers the stale request").status
            }
            futures_util::future::Either::Right(_) => {
                panic!("the stale endpoint request exceeded its original budget")
            }
        }
    })
}

fn sse_replacement_with_retired_endpoint(log: &Path) -> (Wire, Peer, String) {
    let mut original = Wire::open(Transport::Sse, log);
    let mut owner = original._peer.take().unwrap();
    let (discovery, retired) = sse_identity(&original);
    original.close();
    let dropped_at = Instant::now();
    drop(original);
    let cleanup_deadline = dropped_at + WAIT;
    let native = NativeHttpTransport::new();
    loop {
        let budget = cleanup_deadline.saturating_duration_since(Instant::now());
        assert!(!budget.is_zero(), "the original endpoint must retire within WAIT");
        match sse_probe_status(&native, &retired, budget) {
            404 => break,
            202 => std::thread::sleep(Duration::from_millis(10)),
            status => panic!("unexpected retired endpoint probe status {status}"),
        }
    }
    assert!(dropped_at.elapsed() <= WAIT);
    assert!(owner.child.try_wait().unwrap().is_none());
    let replacement = sse_reconnect(&discovery);
    assert_ne!(sse_identity(&replacement).1, retired);
    (replacement, owner, retired)
}

#[test]
fn native_legacy_sse_retired_endpoint_cannot_change_the_replacement_catalog() {
    let scratch = Scratch::new();
    let log = scratch.0.join("sse-retired-change.jsonl");
    let (mut wire, owner, retired) = sse_replacement_with_retired_endpoint(&log);
    let notices = Notices::default();
    let before = wire.call(2, "tools/list", json!({}), &notices, None).unwrap();
    assert_eq!(before["result"]["tools"][0]["name"], "echo_0");

    let stale_id = 7001;
    let status = sse_post_request_status(
        &wire.native,
        &retired,
        json!({
            "jsonrpc":"2.0",
            "id":stale_id,
            "method":"tools/call",
            "params":{"name":"change","arguments":{}}
        }),
        HANG_GUARD,
    );
    let after = wire.call(3, "tools/list", json!({}), &notices, None).unwrap();
    let resource = wire
        .call(4, "resources/read", json!({"uri":"test://note"}), &notices, None)
        .unwrap();
    let handled = transcript(&log)
        .iter()
        .any(|frame| frame["id"] == stale_id && frame["method"] == "tools/call");
    assert_eq!(status, 404);
    assert_eq!(
        after["result"]["tools"][0]["name"], "echo_0",
        "a retired SSE endpoint must not change the replacement catalog; reply={after}; resource={resource}; stale_handled={handled}"
    );
    assert_eq!(resource["result"]["contents"][0]["text"], "wire-note-0");
    assert!(!handled, "a retired endpoint must refuse before Protocol.handle");
    assert!(notices.frames.lock().unwrap().is_empty());
    wire.close();
    drop(wire);
    drop(owner);
    #[cfg(unix)]
    wait_until("the product to reap the fixture children", &[], || {
        fixture_children_are_reaped(&log)
    });
}

#[test]
fn native_legacy_sse_retired_endpoint_cannot_publish_to_the_replacement_subscription() {
    let scratch = Scratch::new();
    let log = scratch.0.join("sse-retired-publish.jsonl");
    let (mut wire, owner, retired) = sse_replacement_with_retired_endpoint(&log);
    let subscribed = wire
        .call(
            2,
            "resources/subscribe",
            json!({"uri":"test://note"}),
            &Notices::default(),
            None,
        )
        .unwrap();
    assert_eq!(subscribed["id"], 2);
    let before = wire
        .call(3, "tools/list", json!({}), &Notices::default(), None)
        .unwrap();
    assert_eq!(before["result"]["tools"][0]["name"], "echo_0");
    let stopped = Arc::new(AtomicBool::new(false));
    let notices = Notices {
        frames: Mutex::new(Vec::new()),
        stop: Some(Arc::clone(&stopped)),
    };

    let stale_id = 7002;
    let status = sse_post_request_status(
        &wire.native,
        &retired,
        json!({
            "jsonrpc":"2.0",
            "id":stale_id,
            "method":"tools/call",
            "params":{"name":"publish","arguments":{}}
        }),
        HANG_GUARD,
    );
    wire.listen(&notices, &stopped);
    let received = notices.frames.lock().unwrap().clone();
    let after = wire
        .call(4, "tools/list", json!({}), &Notices::default(), None)
        .unwrap();
    let resource = wire
        .call(
            5,
            "resources/read",
            json!({"uri":"test://note"}),
            &Notices::default(),
            None,
        )
        .unwrap();
    let handled = transcript(&log)
        .iter()
        .any(|frame| frame["id"] == stale_id && frame["method"] == "tools/call");
    assert_eq!(status, 404);
    assert!(
        received.is_empty(),
        "a retired SSE endpoint must not broadcast to a replacement subscription; received={received:?}; reply={after}; resource={resource}; stale_handled={handled}"
    );
    assert!(!stopped.load(Ordering::SeqCst));
    assert_eq!(after["result"]["tools"][0]["name"], "echo_0");
    assert_eq!(resource["result"]["contents"][0]["text"], "wire-note-0");
    assert!(!handled, "a retired endpoint must refuse before Protocol.handle");
    let unsubscribed = wire
        .call(
            6,
            "resources/unsubscribe",
            json!({"uri":"test://note"}),
            &Notices::default(),
            None,
        )
        .unwrap();
    assert_eq!(unsubscribed["id"], 6);
    wire.close();
    drop(wire);
    drop(owner);
    #[cfg(unix)]
    wait_until("the product to reap the fixture children", &[], || {
        fixture_children_are_reaped(&log)
    });
}
