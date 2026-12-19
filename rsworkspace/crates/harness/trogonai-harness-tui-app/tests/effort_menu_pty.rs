//! Production native effort selection, persistence, and outgoing gateway requests.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "support/tui_binary.rs"]
mod tui_binary;

use std::cell::Cell;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How to get the real tmux these tests drive.
const INSTALL_SHELLS: &str = "run `mise run github:workflows:ci-cargo:install-test-shells` and put its bin directory (rsworkspace/target/test-shells/bin, or $TROGONAI_TEST_SHELLS_DIR/bin when that is set) on PATH";

/// Set where the test shells are installed first (CI runs `INSTALL_SHELLS`), so
/// a missing tmux fails the test instead of skipping it.
const REQUIRE_SHELLS: &str = "TROGONAI_REQUIRE_TEST_SHELLS";

/// Whether tmux runs here. A machine without it skips the test with the reason
/// on stderr (libtest cannot report a test as skipped from inside it), unless
/// `REQUIRE_SHELLS` is set: there a missing tmux fails.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "This test crate has no injected `Environment`; `TROGONAI_REQUIRE_TEST_SHELLS` is set by the person or CI run that installed the shells, and the read is not rerouted."
    )
)]
fn tmux_runs() -> bool {
    match Command::new("tmux").arg("-V").output() {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && std::env::var_os(REQUIRE_SHELLS).is_none() => {
            eprintln!(
                "skipping: tmux is not installed here ({error}); {INSTALL_SHELLS}, or set {REQUIRE_SHELLS}=1 to fail instead"
            );
            false
        }
        Err(error) => panic!("tmux is required for native effort acceptance: {error}; {INSTALL_SHELLS}"),
    }
}

const WAIT: Duration = Duration::from_secs(15);

const PICKER_SETTLE: Duration = Duration::from_millis(400);

enum CatalogReply {
    Models(Vec<&'static str>),
    Hold,
    Unavailable,
}

enum ToolReply {
    Question,
    Approval,
}

impl ToolReply {
    fn event(&self) -> serde_json::Value {
        let (name, input) = match self {
            Self::Question => (
                "ask_user_question",
                serde_json::json!({"questions":[{"question":"Keep current effort?","options":[{"label":"Yes"},{"label":"No"}]}]}),
            ),
            Self::Approval => (
                "shell",
                serde_json::json!({"command":"printf EFFORT_APPROVAL_ACCEPTED"}),
            ),
        };
        serde_json::json!({"type":"tool-call","toolCallId":"effort-owner","toolName":name,"input":input})
    }
}

/// A gateway whose model catalog answers are scripted per request, and whose
/// chat endpoint always answers one short turn.
struct ScriptedGateway {
    origin: String,
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
    release: Arc<AtomicBool>,
    next_tool: Arc<Mutex<Option<ToolReply>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl ScriptedGateway {
    fn new(script: impl Fn(usize) -> CatalogReply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback fixture binds");
        listener.set_nonblocking(true).expect("bounded accepts");
        let origin = format!("http://{}", listener.local_addr().expect("fixture address"));
        let catalog_requests = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = requests.clone();
        let release = Arc::new(AtomicBool::new(true));
        let released = release.clone();
        let next_tool = Arc::new(Mutex::new(None));
        let next_reply = next_tool.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let script = Arc::new(script);
        let counted = Arc::clone(&catalog_requests);
        let stopped = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            let connections = Mutex::new(Vec::new());
            while !stopped.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((socket, _)) => {
                        let script = Arc::clone(&script);
                        let counted = Arc::clone(&counted);
                        let stopped = Arc::clone(&stopped);
                        let captured = captured.clone();
                        let released = released.clone();
                        let next_reply = next_reply.clone();
                        connections.lock().unwrap().push(thread::spawn(move || {
                            serve(
                                socket,
                                script.as_ref(),
                                &counted,
                                &stopped,
                                &captured,
                                &released,
                                &next_reply,
                            );
                        }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("fixture accept failed: {error}"),
                }
            }
            for connection in connections.into_inner().unwrap() {
                let _ = connection.join();
            }
        });
        Self {
            origin,
            requests,
            release,
            next_tool,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for ScriptedGateway {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn serve(
    mut socket: TcpStream,
    script: &(dyn Fn(usize) -> CatalogReply + Send + Sync),
    catalog_requests: &AtomicUsize,
    stopped: &AtomicBool,
    captured: &Mutex<Vec<serde_json::Value>>,
    released: &AtomicBool,
    next_reply: &Mutex<Option<ToolReply>>,
) {
    socket.set_nonblocking(false).expect("blocking socket");
    socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("bounded reads");
    let mut request = Vec::new();
    let mut byte = [0_u8];
    while !request.ends_with(b"\r\n\r\n") {
        match socket.read(&mut byte) {
            Ok(1) => request.push(byte[0]),
            Ok(_) => return,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if stopped.load(Ordering::SeqCst) {
                    return;
                }
            }
            Err(_) => return,
        }
    }
    let head = String::from_utf8_lossy(&request).into_owned();
    let length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut payload = vec![0_u8; length];
    let mut filled = 0;
    while filled < length {
        match socket.read(&mut payload[filled..]) {
            Ok(0) => return,
            Ok(read) => filled += read,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return,
        }
    }
    if head.starts_with("POST ") {
        captured.lock().unwrap().push(serde_json::from_slice(&payload).unwrap());
        while !released.load(Ordering::SeqCst) && !stopped.load(Ordering::SeqCst) {
            sleep(Duration::from_millis(5));
        }
        let body = if let Some(reply) = next_reply.lock().unwrap().take() {
            format!(
                "data: {}\n\ndata: {{\"type\":\"finish\",\"finishReason\":{{\"unified\":\"tool-calls\"}}}}\n\ndata: [DONE]\n\n",
                reply.event()
            )
        } else {
            concat!(
                "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"CATALOG_FIXTURE_ANSWER\"}\n\n",
                "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
                "data: [DONE]\n\n",
            )
            .to_owned()
        };
        let _ = write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        return;
    }
    let number = catalog_requests.fetch_add(1, Ordering::SeqCst) + 1;
    match script(number) {
        CatalogReply::Models(ids) => {
            let data: Vec<_> = ids
                .iter()
                .map(|id| serde_json::json!({"id": id, "type": "language", "tags": ["tool-use"], "fast_options": [{"type":"toggle"}], "reasoning_options": if id.ends_with("/plain") { serde_json::json!([]) } else if id.ends_with("/overlap") { serde_json::json!([{"type":"effort","values":["low","high","xhigh","future-tier","provider-default"]}]) } else { serde_json::json!([{"type":"effort","values":["low","high","future-tier"]}]) }}))
                .collect();
            let body = serde_json::json!({ "data": data }).to_string();
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        CatalogReply::Hold => {
            while !stopped.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(5));
            }
        }
        CatalogReply::Unavailable => {
            let _ = write!(
                socket,
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
    }
}

struct PaneSnapshot {
    columns: u16,
    rows: u16,
    styled: String,
    grid: trogonai_harness_terminal::engine::Grid,
}

impl PaneSnapshot {
    fn new(columns: u16, rows: u16, styled: String) -> Self {
        let mut grid = trogonai_harness_terminal::engine::Grid::new(columns, rows).unwrap();
        for (index, line) in styled.lines().enumerate() {
            grid.feed(format!("\x1b[{};1H{line}", index + 1).as_bytes()).unwrap();
        }
        Self {
            columns,
            rows,
            styled,
            grid,
        }
    }

    fn text(&self) -> String {
        (1..=self.rows)
            .map(|row| {
                (1..=self.columns)
                    .map(|column| self.grid.cell_at(row, column).unwrap().codepoint)
                    .filter(|ch| *ch != '\0')
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn option_style(&self, label: &str) -> Option<trogonai_harness_terminal::engine::Style> {
        for row in 1..=self.rows {
            let line: String = (1..=self.columns)
                .map(|col| self.grid.cell_at(row, col).unwrap().codepoint)
                .collect();
            if line.trim() == label || line.trim() == format!("{label} (current)") {
                let column = line.chars().position(|ch| !ch.is_whitespace())? as u16 + 1;
                return Some(self.grid.cell_at(row, column)?.style);
            }
        }
        None
    }

    fn resized_effort(&self, columns: u16, rows: u16) -> bool {
        let text = self.text();
        self.columns == columns
            && self.rows == rows
            && self.styled.lines().count() <= usize::from(rows)
            && text.lines().any(|line| line == "─".repeat(usize::from(columns)))
            && text.contains("default")
            && text.contains("CATALOG_FIXTURE_ANSWER")
    }
}

struct TmuxTrogonai {
    socket: PathBuf,
    home: PathBuf,
    pane: String,
    generation: Cell<usize>,
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
}

impl TmuxTrogonai {
    fn start(label: &str, gateway: &ScriptedGateway) -> Self {
        Self::start_with_model(label, gateway, "acme/original-model")
    }

    fn start_with_model(label: &str, gateway: &ScriptedGateway, model: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the clock is after 1970")
            .as_nanos();
        let unique = format!("{label}-{}-{stamp}", std::process::id());
        let home = scratch_root().join(format!("trogonai-effort-{unique}"));
        std::fs::create_dir_all(home.join(".trogonai-agent")).expect("a scratch profile is writable");
        std::fs::create_dir_all(home.join("workspace")).expect("a scratch workspace is writable");
        std::fs::write(
            home.join(".trogonai-agent/settings.json"),
            serde_json::json!({"context":false,"session_titles":false,"permission_mode":"ask","models":{"gateway":model},"notifications":{"turn_end":false,"attention_required":false,"max":false}}).to_string(),
        )
        .expect("scratch settings are writable");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(home.join(".trogonai-agent"), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(
            home.join(".trogonai-agent/settings.json"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let home = home.canonicalize().expect("the scratch home exists");
        // A Unix socket path holds about 100 bytes, which macOS' per-user temp directory
        // alone nearly fills, so the socket sits directly under /tmp as the other tmux tests do.
        let socket = PathBuf::from(format!("/tmp/trogonai-tmux-{unique}"));
        std::fs::write(home.join("tmux.conf"), "set -g remain-on-exit on\nset -g status off\n")
            .expect("the isolated tmux configuration is writable");
        let mut server = Self {
            socket,
            home: home.clone(),
            pane: String::new(),
            generation: Cell::new(0),
            requests: Arc::clone(&gateway.requests),
        };
        let chat_url = format!("{}/chat", gateway.origin);
        server.tmux(&[
            "-f",
            &home.join("tmux.conf").to_string_lossy(),
            "new-session",
            "-d",
            "-x",
            "120",
            "-y",
            "40",
            "-c",
            &home.join("workspace").to_string_lossy(),
            "-e",
            &format!("HOME={}", home.display()),
            "-e",
            "TROGONAI_AGENT_AUTO_UPGRADE=0",
            "-e",
            "TROGONAI_AGENT_DISABLE_KEYCHAIN=1",
            "-e",
            "TERM=xterm-256color",
            "-e",
            "AI_GATEWAY_API_KEY=fixture-catalog-key",
            "-e",
            &format!("TROGONAI_AGENT_GATEWAY_BASE_URL={}", gateway.origin),
            "-e",
            &format!("TROGONAI_AGENT_GATEWAY_CHAT_URL={chat_url}"),
            "-e",
            "NO_PROXY=127.0.0.1,localhost",
            &server.launch_command(),
            ";",
            "pipe-pane",
            "-O",
            &server.pipe_command(),
        ]);
        server.pane = server.tmux(&["display-message", "-p", "#{pane_id}"]);
        server.wait_for_screen("the composer", |screen| screen.contains('┃'));
        server
    }

    fn launch_command(&self) -> String {
        let generation = self.generation.get();
        let output = self.home.join(format!("native-{generation}.pty.internal.trogonai.md"));
        let command = format!("{} tui", tui_binary::path());
        std::fs::write(
            self.home
                .join(format!("native-{generation}.launch.internal.trogonai.md")),
            serde_json::to_vec_pretty(&serde_json::json!({
                "generation": generation,
                "executable": tui_binary::path(),
                "arguments": ["tui"],
                "pty_output": output,
                "stderr": "original pane PTY; included in pty_output",
                "command": command,
            }))
            .unwrap(),
        )
        .expect("the native launch receipt is writable");
        command
    }

    fn pipe_command(&self) -> String {
        let path = self
            .home
            .join(format!("native-{}.pty.internal.trogonai.md", self.generation.get()));
        format!("cat >{}", shell_argument(&path.to_string_lossy()))
    }

    fn force_restart(&self) {
        let generation = self.generation.get();
        std::fs::write(
            self.home
                .join(format!("native-{generation}.before-restart.internal.trogonai.md")),
            self.pane_diagnostics(),
        )
        .expect("the original pane snapshot is writable");
        self.generation.set(generation + 1);
        self.tmux(&[
            "respawn-pane",
            "-k",
            "-t",
            &self.pane,
            &self.launch_command(),
            ";",
            "pipe-pane",
            "-O",
            "-t",
            &self.pane,
            &self.pipe_command(),
        ]);
    }

    fn pane_diagnostics(&self) -> String {
        let captured = Command::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .args([
                "display-message",
                "-p",
                "-t",
                &self.pane,
                "pane_id=#{pane_id} pane_pid=#{pane_pid} pane_dead=#{pane_dead} pane_dead_status=#{pane_dead_status} pane_dead_signal=#{pane_dead_signal} columns=#{pane_width} rows=#{pane_height}",
                ";",
                "capture-pane",
                "-p",
                "-e",
                "-J",
                "-S",
                "-",
                "-t",
                &self.pane,
            ])
            .env_remove("TMUX")
            .output();
        match captured {
            Ok(output) => format!(
                "generation={}\nstatus={}\nstdout:\n{}\nstderr:\n{}",
                self.generation.get(),
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            ),
            Err(error) => format!("pane capture failed: {error}"),
        }
    }

    fn tmux(&self, args: &[&str]) -> String {
        let output = Command::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .args(args)
            .env_remove("TMUX")
            .output()
            .expect("tmux runs");
        assert!(
            output.status.success(),
            "tmux {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn screen(&self) -> String {
        self.tmux(&["capture-pane", "-p", "-J", "-t", &self.pane])
    }

    fn wait_for_screen(&self, what: &str, mut done: impl FnMut(&str) -> bool) {
        let deadline = Instant::now() + WAIT;
        loop {
            let screen = self.screen();
            if done(&screen) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; screen:\n{screen}"
            );
            sleep(Duration::from_millis(20));
        }
    }

    fn snapshot(&self) -> PaneSnapshot {
        let capture = self.tmux(&[
            "display-message",
            "-p",
            "-t",
            &self.pane,
            "#{pane_width} #{pane_height}",
            ";",
            "capture-pane",
            "-p",
            "-e",
            "-t",
            &self.pane,
        ]);
        let (geometry, styled) = capture.split_once('\n').unwrap_or((&capture, ""));
        let (columns, rows) = geometry.split_once(' ').expect("pane dimensions");
        PaneSnapshot::new(columns.parse().unwrap(), rows.parse().unwrap(), styled.to_owned())
    }

    fn wait_for_snapshot(&self, what: &str, mut done: impl FnMut(&PaneSnapshot) -> bool) -> PaneSnapshot {
        let deadline = Instant::now() + WAIT;
        loop {
            let snapshot = self.snapshot();
            if done(&snapshot) {
                return snapshot;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; geometry={}x{}; styled capture:\n{}",
                snapshot.columns,
                snapshot.rows,
                snapshot.styled
            );
            sleep(Duration::from_millis(20));
        }
    }

    fn submit(&self, text: &str) {
        self.tmux(&["send-keys", "-t", &self.pane, "-l", text]);
        self.wait_for_screen("the draft", |screen| screen.contains(text));
        self.tmux(&["send-keys", "-t", &self.pane, "Enter"]);
    }

    fn press(&self, key: &str) {
        self.tmux(&["send-keys", "-t", &self.pane, key]);
    }

    fn ready(&self) {
        self.open_picker();
        self.wait_for_screen("ready catalog", |s| s.contains("Note: Gateway catalog"));
        self.press("Escape");
        self.wait_for_screen("closed catalog", |s| !s.contains("Models "));
    }

    fn open_picker(&self) {
        sleep(PICKER_SETTLE);
        self.press("C-p");
        sleep(PICKER_SETTLE);
    }
}

impl Drop for TmuxTrogonai {
    fn drop(&mut self) {
        let failed = thread::panicking();
        if failed {
            let _ = std::fs::write(
                self.home.join("pane-failure.internal.trogonai.md"),
                self.pane_diagnostics(),
            );
            if let Ok(requests) = self.requests.lock()
                && let Ok(bytes) = serde_json::to_vec_pretty(&*requests)
            {
                let _ = std::fs::write(self.home.join("gateway-requests.internal.trogonai.md"), bytes);
            }
            let _ = writeln!(
                std::io::stderr(),
                "retained failed effort profile: {}",
                self.home.display()
            );
        }
        let _ = Command::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .arg("kill-server")
            .output();
        let _ = std::fs::remove_file(&self.socket);
        if !failed {
            remove_scratch(&self.home);
        }
    }
}

fn remove_scratch(home: &Path) {
    let _ = std::fs::remove_dir_all(home);
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        sleep(Duration::from_millis(20));
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn public_model_selection_reaches_next_request_and_preserves_held_request() {
    if !tmux_runs() {
        return;
    }
    let gateway = ScriptedGateway::new(|_| CatalogReply::Models(vec!["acme/original-model"]));
    let trogonai = TmuxTrogonai::start("model-effort", &gateway);
    trogonai.ready();
    trogonai.submit("/model acme/original-model");
    trogonai.wait_for_screen("model command", |s| {
        s.contains("Switched to acme/original-model") && s.contains("┃")
    });
    trogonai.open_picker();
    trogonai.wait_for_screen("model menu", |s| {
        s.contains("Models") && s.contains("Note: Gateway catalog")
    });
    trogonai.press("Enter");
    trogonai.wait_for_screen("effort stage", |s| s.contains("Effort") && s.contains("future-tier"));
    trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "-l", "high"]);
    trogonai.press("Enter");
    trogonai.wait_for_screen("speed stage", |s| s.contains("Fast mode"));
    trogonai.press("Enter");
    trogonai.wait_for_screen("model applied", |s| !s.contains("Fast mode"));
    gateway.release.store(false, Ordering::SeqCst);
    trogonai.submit("Hold this response.");
    wait_for("held request", || gateway.requests.lock().unwrap().len() == 1);
    let held = gateway.requests.lock().unwrap()[0].clone();
    assert_eq!(held["reasoning"], "high");
    assert_eq!(held["providerOptions"]["gateway"]["speed"], "fast");
    trogonai.open_picker();
    trogonai.wait_for_screen("busy model menu", |s| {
        s.contains("Models") && s.contains("Note: Gateway catalog")
    });
    trogonai.press("Enter");
    trogonai.wait_for_screen("busy effort stage", |s| {
        s.contains("Effort") && s.contains("future-tier")
    });
    trogonai.press("Enter");
    trogonai.wait_for_screen("busy speed stage", |s| s.contains("Fast mode"));
    trogonai.press("Down");
    trogonai.press("Enter");
    trogonai.wait_for_screen("busy selection applied", |s| !s.contains("Fast mode"));
    assert_eq!(gateway.requests.lock().unwrap()[0], held);
    gateway.release.store(true, Ordering::SeqCst);
    trogonai.wait_for_screen("finished held response", |s| s.contains("CATALOG_FIXTURE_ANSWER"));
    trogonai.submit("Default effort next.");
    wait_for("next request", || gateway.requests.lock().unwrap().len() == 2);
    let next = gateway.requests.lock().unwrap()[1].clone();
    assert!(next.get("reasoning").is_none());
    assert!(next["providerOptions"]["gateway"].get("speed").is_none());
    trogonai.wait_for_screen("second answer", |s| s.matches("CATALOG_FIXTURE_ANSWER").count() >= 2);
    trogonai.open_picker();
    trogonai.wait_for_screen("rollback model menu", |s| s.contains("Models"));
    trogonai.press("Enter");
    trogonai.wait_for_screen("rollback effort", |s| s.contains("Effort"));
    trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "-l", "future-tier"]);
    trogonai.press("Enter");
    trogonai.wait_for_screen("abandoned speed", |s| s.contains("Fast mode"));
    trogonai.press("Escape");
    trogonai.wait_for_screen("abandoned menu closed", |s| !s.contains("Fast mode"));
    trogonai.submit("After abandoned model selection.");
    wait_for("rollback request", || gateway.requests.lock().unwrap().len() == 3);
    let rolled_back = gateway.requests.lock().unwrap()[2].clone();
    assert!(rolled_back.get("reasoning").is_none());
    assert!(rolled_back["providerOptions"]["gateway"].get("speed").is_none());
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The person running the suite names the scratch root through `TROGONAI_AGENT_TEST_SCRATCH_ROOT`, and a test has no injected environment to read it from."
    )
)]
fn scratch_root() -> PathBuf {
    std::env::var_os("TROGONAI_AGENT_TEST_SCRATCH_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

fn shell_argument(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_failed_effort_pane_retains_startup_stderr_scrollback_and_profile() {
    if !tmux_runs() {
        return;
    }
    let gateway = ScriptedGateway::new(|_| CatalogReply::Models(vec!["acme/original-model"]));
    let retained_home = Mutex::new(None);
    let observed_refusal = AtomicBool::new(false);
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let trogonai = TmuxTrogonai::start("failure-evidence", &gateway);
        *retained_home.lock().unwrap() = Some(trogonai.home.clone());
        let output = trogonai.home.join("expected-refusal.pty.internal.trogonai.md");
        // The shell reports the CLI's exit status itself rather than leaving it
        // to tmux. Respawned out of a running TUI, tmux 3.3 on Linux misses the
        // new process's SIGCHLD several times in ten: the CLI is a zombie it
        // never reaps, so `pane_dead_status` stays empty however long we wait,
        // until some later child exit makes it look again.
        let command = format!(
            "printf '%s\\n' EFFORT_EXPECTED_FAILURE_HISTORY; if [ -t 2 ]; then printf '%s\\n' EFFORT_STDERR_IS_TTY; fi; {} mcp auth; cli_status=$?; printf 'EFFORT_EXIT_STATUS=%s\\n' \"$cli_status\"; exit \"$cli_status\"",
            shell_argument(tui_binary::path()),
        );
        trogonai.tmux(&[
            "respawn-pane",
            "-k",
            "-t",
            &trogonai.pane,
            &command,
            ";",
            "pipe-pane",
            "-O",
            "-t",
            &trogonai.pane,
            &format!("cat >{}", shell_argument(&output.to_string_lossy())),
        ]);
        let pane_state = || {
            trogonai.tmux(&[
                "display-message",
                "-p",
                "-t",
                &trogonai.pane,
                "#{pane_dead} #{pane_dead_status}",
            ])
        };
        let refused = || {
            let piped = std::fs::read_to_string(&output).unwrap_or_default();
            piped.contains("usage: trogonai-agent mcp auth") && piped.contains("EFFORT_EXIT_STATUS=1\r\n")
        };
        let deadline = Instant::now() + WAIT;
        while !(pane_state().starts_with('1') && refused()) {
            // Name what was seen, not only that time ran out: whether the pane
            // died, what tmux knows of its status, and what reached the piped
            // output and the screen.
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the actual missing-name refusal\n\
                 pane dead/status: {:?}\npiped output: {:?}\nscreen:\n{}",
                pane_state(),
                std::fs::read_to_string(&output),
                trogonai.tmux(&["capture-pane", "-p", "-J", "-S", "-", "-t", &trogonai.pane]),
            );
            sleep(Duration::from_millis(20));
        }
        assert!(
            trogonai
                .tmux(&["capture-pane", "-p", "-J", "-S", "-", "-t", &trogonai.pane])
                .contains("EFFORT_EXPECTED_FAILURE_HISTORY")
        );
        assert!(
            std::fs::read_to_string(&output)
                .unwrap()
                .contains("EFFORT_STDERR_IS_TTY")
        );
        observed_refusal.store(true, Ordering::SeqCst);
        trogonai.wait_for_screen("the intentionally refused startup", |_| false);
    }));
    assert!(
        observed_refusal.load(Ordering::SeqCst),
        "the fixture must observe the intended public refusal before unwinding"
    );
    assert!(failed.is_err(), "the actual CLI startup must refuse");
    let home = retained_home.into_inner().unwrap().unwrap();
    assert!(home.exists(), "failed pane evidence must survive fixture drop");
    let stderr = std::fs::read_to_string(home.join("expected-refusal.pty.internal.trogonai.md"))
        .expect("actual startup stderr is retained");
    assert!(stderr.contains("usage: trogonai-agent mcp auth"), "{stderr}");
    // The status as the shell saw it. tmux's own `pane_dead_status` waits on
    // a SIGCHLD it can miss (see the respawned command), so it is not held.
    assert!(stderr.contains("EFFORT_EXIT_STATUS=1\r\n"), "{stderr}");
    let pane = std::fs::read_to_string(home.join("pane-failure.internal.trogonai.md"))
        .expect("the failed pane snapshot is retained");
    assert!(pane.contains("pane_dead=1"), "{pane}");
    assert!(pane.contains("EFFORT_EXPECTED_FAILURE_HISTORY"), "{pane}");
    remove_scratch(&home);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn effort_changes_only_depth_persists_and_reloads_through_the_native_profile() {
    if !tmux_runs() {
        return;
    }
    let gateway = ScriptedGateway::new(|_| CatalogReply::Models(vec!["acme/original-model"]));
    let trogonai = TmuxTrogonai::start("effort-profile", &gateway);
    trogonai.ready();
    trogonai.submit("/effort high");
    trogonai.wait_for_screen("effort command finished", |s| {
        s.contains("saved to user settings")
            || s.contains("Saved to user settings")
            || s.contains("SettingsStoreUnavailable")
    });
    assert!(
        !trogonai.screen().contains("SettingsStoreUnavailable"),
        "{}",
        trogonai.screen()
    );
    wait_for("saved effort", || {
        std::fs::read_to_string(trogonai.home.join(".trogonai-agent/settings.json"))
            .unwrap()
            .contains("high")
    });
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(trogonai.home.join(".trogonai-agent/settings.json")).unwrap()).unwrap();
    assert_eq!(saved["effort"], "high");
    assert_eq!(saved["models"]["gateway"], "acme/original-model");
    assert!(saved.get("fast_mode").is_none());
    trogonai.submit("First effort request.");
    wait_for("request", || gateway.requests.lock().unwrap().len() == 1);
    assert_eq!(gateway.requests.lock().unwrap()[0]["reasoning"], "high");
    trogonai.wait_for_screen("answer", |s| s.contains("CATALOG_FIXTURE_ANSWER"));
    trogonai.force_restart();
    trogonai.wait_for_screen("reloaded composer", |s| s.contains('┃'));
    trogonai.submit("Reloaded effort request.");
    wait_for("reloaded request", || gateway.requests.lock().unwrap().len() == 2);
    assert_eq!(gateway.requests.lock().unwrap()[1]["reasoning"], "high");
    trogonai.wait_for_screen("reloaded answer", |s| s.contains("CATALOG_FIXTURE_ANSWER"));
    trogonai.submit("/effort HIGH");
    trogonai.wait_for_screen("exact-name validation", |s| {
        s.contains("levels for") && s.contains("future-tier")
    });
    trogonai.submit("/effort");
    trogonai.wait_for_screen("current marker", |s| s.contains("high (current)"));
    trogonai.press("Down");
    trogonai.wait_for_screen("independent current marker", |s| s.contains("high (current)"));
    trogonai.press("Escape");
    trogonai.wait_for_screen("closed effort menu", |s| !s.contains("high (current)"));
    trogonai.submit("/effort default");
    trogonai.submit("Default effort request.");
    wait_for("default request", || gateway.requests.lock().unwrap().len() == 3);
    assert!(gateway.requests.lock().unwrap()[2].get("reasoning").is_none());
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn effort_completion_filters_current_model_wraps_and_commits_with_tab_and_enter() {
    if !tmux_runs() {
        return;
    }
    let gateway = ScriptedGateway::new(|_| CatalogReply::Models(vec!["acme/original-model"]));
    let trogonai = TmuxTrogonai::start("effort-tab", &gateway);
    trogonai.ready();
    trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "-l", "/eff"]);
    trogonai.press("Tab");
    trogonai.wait_for_screen("effort column", |s| s.contains("default (current)"));
    trogonai.press("Up");
    trogonai.press("Tab");
    trogonai.wait_for_screen("wrapped completion", |s| s.contains("/effort future-tier"));
    trogonai.press("Enter");
    trogonai.submit("Completed effort request.");
    wait_for("completed request", || gateway.requests.lock().unwrap().len() == 1);
    assert_eq!(gateway.requests.lock().unwrap()[0]["reasoning"], "future-tier");
    trogonai.wait_for_screen("answer", |s| s.contains("CATALOG_FIXTURE_ANSWER"));
    trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "-l", "/effort h"]);
    trogonai.press("Tab");
    trogonai.wait_for_screen("filtered column", |s| s.contains("Effort") && s.contains("high"));
    trogonai.press("BSpace");
    trogonai.wait_for_screen("valid query edit reopens", |s| {
        s.contains("default") && s.contains("future-tier (current)")
    });
    trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "-l", "h"]);
    trogonai.wait_for_screen("edited filter", |s| {
        s.contains("high") && !s.contains("future-tier (current)")
    });
    trogonai.press("Enter");
    trogonai.submit("Filtered effort request.");
    wait_for("filtered request", || gateway.requests.lock().unwrap().len() == 2);
    assert_eq!(gateway.requests.lock().unwrap()[1]["reasoning"], "high");
    trogonai.wait_for_screen("filtered answer", |s| s.matches("CATALOG_FIXTURE_ANSWER").count() >= 2);
    trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "-l", "/effort missing"]);
    trogonai.press("Tab");
    trogonai.wait_for_screen("no matching level", |s| s.contains("no matching"));
    trogonai.press("Enter");
    trogonai.wait_for_screen("unsupported level notice", |s| {
        s.contains("levels for") && !s.contains("no matching")
    });
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn filtered_effort_enter_and_tab_follow_the_visible_highlight_instead_of_the_exact_query() {
    if !tmux_runs() {
        return;
    }
    let gateway = ScriptedGateway::new(|_| CatalogReply::Models(vec!["acme/overlap"]));
    let trogonai = TmuxTrogonai::start_with_model("effort-overlap", &gateway, "acme/overlap");
    trogonai.ready();
    trogonai.submit("/effort low");
    wait_for("initial low preference", || {
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(trogonai.home.join(".trogonai-agent/settings.json")).unwrap())
                .unwrap();
        saved["effort"] == "low"
    });
    for (index, (query, selected, key, navigate)) in [
        ("high", "xhigh", "Enter", true),
        ("high", "xhigh", "Tab", true),
        ("default", "provider-default", "Enter", true),
        ("default", "provider-default", "Tab", true),
        ("default", "default", "Enter", false),
    ]
    .into_iter()
    .enumerate()
    {
        trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "-l", &format!("/effort {query}")]);
        trogonai.press("Tab");
        trogonai.wait_for_screen("overlapping effort matches", |s| {
            s.contains("Effort") && s.contains(selected)
        });
        let initial = trogonai.wait_for_snapshot(
            &format!("initial highlighted {query} for iteration {index}"),
            |snapshot| {
                snapshot.option_style(query).is_some_and(|style| style.flags.bold)
                    && snapshot.option_style(selected).is_some()
            },
        );
        let selected_style = initial.option_style(query).unwrap();
        if navigate {
            trogonai.press("Down");
            let chosen =
                trogonai.wait_for_snapshot(&format!("highlighted {selected} for iteration {index}"), |snapshot| {
                    snapshot.option_style(selected) == Some(selected_style)
                        && snapshot
                            .option_style(query)
                            .is_some_and(|style| style != selected_style)
                });
            assert_ne!(chosen.option_style(query), Some(selected_style), "{}", chosen.styled);
        }
        trogonai.press(key);
        if key == "Tab" {
            trogonai.wait_for_screen("highlighted Tab completion", |s| {
                s.contains(&format!("/effort {selected}"))
            });
            trogonai.press("Enter");
        }
        trogonai.submit(&format!("Highlighted {key} effort request."));
        wait_for("highlighted actual request", || {
            gateway.requests.lock().unwrap().len() == index + 1
        });
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(trogonai.home.join(".trogonai-agent/settings.json")).unwrap())
                .unwrap();
        let request = gateway.requests.lock().unwrap()[index].clone();
        let (persisted, reasoning) = if selected == "default" {
            ("auto", None)
        } else {
            (selected, Some(selected))
        };
        assert_eq!(
            (saved["effort"].as_str(), request["reasoning"].as_str()),
            (Some(persisted), reasoning)
        );
        if selected == "default" {
            assert!(request.get("reasoning").is_none());
        }
        trogonai.wait_for_screen("highlighted answer", |s| {
            s.matches("CATALOG_FIXTURE_ANSWER").count() == index + 1
        });
    }
    trogonai.submit("/effort");
    trogonai.wait_for_screen("default current marker", |s| s.contains("default (current)"));
    trogonai.press("Down");
    trogonai.wait_for_screen("marker independent of highlight", |s| s.contains("default (current)"));
    trogonai.press("Escape");
    trogonai.wait_for_screen("overlap picker dismissed", |s| !s.contains("default (current)"));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn inline_effort_relinquishes_removed_empty_and_altered_command_drafts() {
    if !tmux_runs() {
        return;
    }
    let gateway = ScriptedGateway::new(|_| CatalogReply::Models(vec!["acme/original-model"]));
    let trogonai = TmuxTrogonai::start("effort-prefix", &gateway);
    trogonai.ready();
    trogonai.submit("/effort high");
    wait_for("initial preference", || {
        std::fs::read_to_string(trogonai.home.join(".trogonai-agent/settings.json"))
            .unwrap()
            .contains("high")
    });
    let mut expected_requests = 0;
    for (label, edits, draft) in [
        ("removed", vec!["BSpace"], "/effor"),
        ("empty", vec!["BSpace"; 7], ""),
        ("altered", vec!["x"], "/effortx"),
    ] {
        trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "-l", "/effort"]);
        trogonai.press("Tab");
        trogonai.wait_for_screen("inline picker", |s| s.contains("high (current)"));
        for edit in edits {
            trogonai.press(edit);
        }
        trogonai.wait_for_screen(label, |s| {
            !s.contains("high (current)") && (draft.is_empty() || s.contains(draft))
        });
        trogonai.press("Enter");
        if !draft.is_empty() {
            expected_requests += 1;
            wait_for("ordinary command-shaped request", || {
                gateway.requests.lock().unwrap().len() == expected_requests
            });
            let request = gateway.requests.lock().unwrap()[expected_requests - 1].clone();
            assert_eq!(request["reasoning"], "high");
            assert!(request.to_string().contains(draft));
            trogonai.wait_for_screen("ordinary reply", |s| {
                s.matches("CATALOG_FIXTURE_ANSWER").count() == expected_requests
            });
        }
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(trogonai.home.join(".trogonai-agent/settings.json")).unwrap())
                .unwrap();
        assert_eq!(saved["effort"], "high");
        assert_eq!(gateway.requests.lock().unwrap().len(), expected_requests);
    }
    trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "-l", "/effort"]);
    trogonai.press("Tab");
    trogonai.wait_for_screen("inline before ordinary draft", |s| s.contains("high (current)"));
    for _ in 0..7 {
        trogonai.press("BSpace");
    }
    trogonai.submit("Ordinary draft retains ownership.");
    wait_for("ordinary request", || {
        gateway.requests.lock().unwrap().len() == expected_requests + 1
    });
    let request = gateway.requests.lock().unwrap()[expected_requests].clone();
    assert_eq!(request["reasoning"], "high");
    assert!(request.to_string().contains("Ordinary draft retains ownership."));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn busy_effort_changes_apply_next_turn_and_escape_closes_only_the_picker() {
    if !tmux_runs() {
        return;
    }
    let gateway = ScriptedGateway::new(|_| CatalogReply::Models(vec!["acme/original-model"]));
    let trogonai = TmuxTrogonai::start("effort-busy", &gateway);
    trogonai.ready();
    gateway.release.store(false, Ordering::SeqCst);
    trogonai.submit("A held response.");
    wait_for("held request", || gateway.requests.lock().unwrap().len() == 1);
    assert!(gateway.requests.lock().unwrap()[0].get("reasoning").is_none());
    trogonai.submit("/effort");
    trogonai.wait_for_screen("busy picker", |s| s.contains("default (current)"));
    trogonai.press("Escape");
    trogonai.wait_for_screen("closed busy picker", |s| !s.contains("default (current)"));
    trogonai.submit("/effort future-tier");
    wait_for("busy preference saved", || {
        std::fs::read_to_string(trogonai.home.join(".trogonai-agent/settings.json"))
            .unwrap()
            .contains("future-tier")
    });
    assert_eq!(gateway.requests.lock().unwrap().len(), 1);
    assert!(gateway.requests.lock().unwrap()[0].get("reasoning").is_none());
    gateway.release.store(true, Ordering::SeqCst);
    trogonai.wait_for_screen("held response finishes", |s| s.contains("CATALOG_FIXTURE_ANSWER"));
    trogonai.submit("The next turn.");
    wait_for("next turn", || gateway.requests.lock().unwrap().len() == 2);
    assert_eq!(gateway.requests.lock().unwrap()[1]["reasoning"], "future-tier");
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn effort_menu_resizes_keeps_the_transcript_tail_and_printable_edits_dismiss_it() {
    if !tmux_runs() {
        return;
    }
    let gateway = ScriptedGateway::new(|_| CatalogReply::Models(vec!["acme/original-model"]));
    let trogonai = TmuxTrogonai::start("effort-resize", &gateway);
    trogonai.ready();
    trogonai.submit("Keep this transcript tail.");
    trogonai.wait_for_screen("answer", |s| s.contains("CATALOG_FIXTURE_ANSWER"));
    trogonai.submit("/effort");
    trogonai.wait_for_screen("effort menu", |s| s.contains("default (current)"));
    let before_resize = trogonai.snapshot();
    assert!(
        !before_resize.resized_effort(40, 12),
        "the old frame must not satisfy resize acceptance"
    );
    for (width, height) in [("40", "12"), ("24", "9"), ("80", "24")] {
        trogonai.tmux(&["resize-window", "-x", width, "-y", height]);
        let snapshot = trogonai.wait_for_snapshot("resized menu and transcript tail", |snapshot| {
            snapshot.resized_effort(width.parse().unwrap(), height.parse().unwrap())
        });
        assert!(
            snapshot.text().contains("CATALOG_FIXTURE_ANSWER"),
            "{}",
            snapshot.styled
        );
        trogonai.press("Up");
        trogonai.wait_for_screen("last level visible", |s| s.contains("future-tier"));
        trogonai.press("Down");
    }
    assert!(trogonai.screen().contains("CATALOG_FIXTURE_ANSWER"));
    trogonai.tmux(&["send-keys", "-t", &trogonai.pane, "-l", "x"]);
    trogonai.wait_for_screen("edit dismisses menu", |s| {
        !s.contains("default (current)") && s.contains("┃ x")
    });
    assert!(
        !std::fs::read_to_string(trogonai.home.join(".trogonai-agent/settings.json"))
            .unwrap()
            .contains("effort")
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn loading_unavailable_and_no_levels_never_change_effort_or_open_a_menu() {
    if !tmux_runs() {
        return;
    }
    for (label, reply, expected) in [
        ("loading", CatalogReply::Hold, "still loading"),
        ("unavailable", CatalogReply::Unavailable, "unavailable"),
    ] {
        let gateway = ScriptedGateway::new(move |_| match reply {
            CatalogReply::Hold => CatalogReply::Hold,
            _ => CatalogReply::Unavailable,
        });
        let trogonai = TmuxTrogonai::start(label, &gateway);
        trogonai.submit("/effort high");
        trogonai.wait_for_screen(expected, |s| s.contains(expected));
        assert!(!trogonai.screen().contains("(current)"));
        assert!(
            !std::fs::read_to_string(trogonai.home.join(".trogonai-agent/settings.json"))
                .unwrap()
                .contains("effort")
        );
    }
    let gateway = ScriptedGateway::new(|_| CatalogReply::Models(vec!["acme/original-model", "acme/plain"]));
    let trogonai = TmuxTrogonai::start("no-levels", &gateway);
    trogonai.ready();
    trogonai.submit("/model acme/plain");
    trogonai.wait_for_screen("plain model", |s| s.contains("Switched to acme/plain"));
    trogonai.submit("/effort default");
    trogonai.wait_for_screen("no levels", |s| s.contains("has no levels to choose from"));
    assert!(!trogonai.screen().contains("(current)"));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn native_questions_and_approvals_keep_input_ownership_over_an_open_effort_menu() {
    if !tmux_runs() {
        return;
    }
    for (label, tool, modal) in [
        ("question-owner", ToolReply::Question, "Keep current effort?"),
        ("approval-owner", ToolReply::Approval, "Enter confirms"),
    ] {
        let gateway = ScriptedGateway::new(|_| CatalogReply::Models(vec!["acme/original-model"]));
        let trogonai = TmuxTrogonai::start(label, &gateway);
        trogonai.ready();
        gateway.release.store(false, Ordering::SeqCst);
        *gateway.next_tool.lock().unwrap() = Some(tool);
        trogonai.submit("Offer the modal while effort is open.");
        wait_for("held tool response", || gateway.requests.lock().unwrap().len() == 1);
        trogonai.submit("/effort");
        trogonai.wait_for_screen("effort menu", |s| s.contains("default (current)"));
        gateway.release.store(true, Ordering::SeqCst);
        trogonai.wait_for_screen(modal, |s| s.contains(modal));
        if label == "question-owner" {
            trogonai.press("Down");
            trogonai.press("Enter");
        } else {
            trogonai.press("1");
        }
        wait_for("tool result request", || gateway.requests.lock().unwrap().len() == 2);
        trogonai.wait_for_screen("modal turn completes", |s| s.contains("CATALOG_FIXTURE_ANSWER"));
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(trogonai.home.join(".trogonai-agent/settings.json")).unwrap())
                .unwrap();
        assert!(saved.get("effort").is_none(), "{label}: {saved}");
        let result = gateway.requests.lock().unwrap()[1].clone();
        assert!(result.get("reasoning").is_none());
        assert!(result.to_string().contains(if label == "question-owner" {
            "No"
        } else {
            "EFFORT_APPROVAL_ACCEPTED"
        }));
    }
}
