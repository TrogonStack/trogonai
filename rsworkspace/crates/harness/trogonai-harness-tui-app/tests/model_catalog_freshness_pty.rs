//! A running `trogonai-agent tui` keeps its model catalog fresh from user activity: a
//! failed catalog retries in the background without stalling prompts, and
//! opening the picker shows a model released mid-session.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "support/tui_binary.rs"]
mod tui_binary;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const WAIT: Duration = Duration::from_secs(15);
const PAST_REOPEN_FLOOR: Duration = Duration::from_millis(5_500);
const PICKER_SETTLE: Duration = Duration::from_millis(400);

enum CatalogReply {
    Models(Vec<&'static str>),
    Unavailable,
    Hold,
    GatedLimitedModels(Arc<AtomicBool>),
}

/// A gateway whose model catalog answers are scripted per request, and whose
/// chat endpoint always answers one short turn.
struct ScriptedGateway {
    origin: String,
    started: Instant,
    catalog_requests: Arc<AtomicUsize>,
    catalog_authenticated: Arc<AtomicBool>,
    chat_requests: Arc<Mutex<Vec<serde_json::Value>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl ScriptedGateway {
    fn new(script: impl Fn(usize) -> CatalogReply + Send + Sync + 'static) -> Self {
        let started = Instant::now();
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback fixture binds");
        listener.set_nonblocking(true).expect("bounded accepts");
        let origin = format!("http://{}", listener.local_addr().expect("fixture address"));
        let catalog_requests = Arc::new(AtomicUsize::new(0));
        let catalog_authenticated = Arc::new(AtomicBool::new(false));
        let chat_requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let script = Arc::new(script);
        let counted = Arc::clone(&catalog_requests);
        let authenticated = Arc::clone(&catalog_authenticated);
        let chatted = Arc::clone(&chat_requests);
        let stopped = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            let connections = Mutex::new(Vec::new());
            while !stopped.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((socket, _)) => {
                        let script = Arc::clone(&script);
                        let counted = Arc::clone(&counted);
                        let authenticated = Arc::clone(&authenticated);
                        let stopped = Arc::clone(&stopped);
                        let chatted = Arc::clone(&chatted);
                        connections.lock().unwrap().push(thread::spawn(move || {
                            serve(
                                socket,
                                script.as_ref(),
                                &counted,
                                &authenticated,
                                &chatted,
                                &stopped,
                                started,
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
            started,
            catalog_requests,
            catalog_authenticated,
            chat_requests,
            stop,
            worker: Some(worker),
        }
    }

    fn catalog_requests(&self) -> usize {
        self.catalog_requests.load(Ordering::SeqCst)
    }

    fn chat_requests(&self) -> Vec<serde_json::Value> {
        self.chat_requests.lock().unwrap().clone()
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
    catalog_authenticated: &AtomicBool,
    chat_requests: &Mutex<Vec<serde_json::Value>>,
    stopped: &AtomicBool,
    started: Instant,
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
                ) =>
            {
                if stopped.load(Ordering::SeqCst) {
                    return;
                }
            }
            Err(_) => return,
        }
    }
    if head.starts_with("POST ") {
        let model = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("ai-language-model-id")
                    .then_some(value.trim())
            })
            .unwrap_or("not supplied");
        eprintln!(
            "catalog fixture POST model={model} at {}ms",
            started.elapsed().as_millis()
        );
        chat_requests
            .lock()
            .unwrap()
            .push(serde_json::from_slice(&payload).expect("chat request JSON"));
        let body = concat!(
            "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"CATALOG_FIXTURE_ANSWER\"}\n\n",
            "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
            "data: [DONE]\n\n",
        );
        let _ = write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        return;
    }
    let target = head
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .unwrap_or("");
    if !matches!(target, "/coding-agent/v1/models" | "/v1/models") {
        eprintln!(
            "catalog fixture other request={target} at {}ms",
            started.elapsed().as_millis()
        );
        let _ = write!(
            socket,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        return;
    }
    let number = catalog_requests.fetch_add(1, Ordering::SeqCst) + 1;
    let authenticated = head.lines().any(|line| {
        line.split_once(':')
            .is_some_and(|(name, value)| name.eq_ignore_ascii_case("authorization") && !value.trim().is_empty())
    });
    catalog_authenticated.store(authenticated, Ordering::SeqCst);
    eprintln!(
        "catalog fixture GET#{number} target={target} authenticated={authenticated} at {}ms",
        started.elapsed().as_millis()
    );
    match script(number) {
        CatalogReply::Models(ids) => {
            let data: Vec<_> = ids
                .iter()
                .map(|id| serde_json::json!({"id": id, "type": "language", "tags": ["tool-use"]}))
                .collect();
            let body = serde_json::json!({ "data": data }).to_string();
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        CatalogReply::Unavailable => {
            let body = "catalog unavailable";
            let _ = write!(
                socket,
                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        CatalogReply::Hold => {
            while !stopped.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(20));
            }
        }
        CatalogReply::GatedLimitedModels(released) => {
            while !released.load(Ordering::SeqCst) && !stopped.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(5));
            }
            if stopped.load(Ordering::SeqCst) {
                return;
            }
            let body = serde_json::json!({"data":[{
                "id":"acme/original-model", "type":"language", "tags":["tool-use"],
                "context_window":65536, "max_tokens":65536
            }]})
            .to_string();
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    }
}

struct TmuxTrogonai {
    socket: PathBuf,
    home: PathBuf,
    pane: String,
}

impl TmuxTrogonai {
    fn start(label: &str, gateway: &ScriptedGateway) -> Option<Self> {
        if Command::new("tmux").arg("-V").output().is_err() {
            eprintln!("SKIPPED: tmux is not installed");
            return None;
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the clock is after 1970")
            .as_nanos();
        let unique = format!("{label}-{}-{stamp}", std::process::id());
        let home = std::env::temp_dir().join(format!("trogonai-catalog-fresh-{unique}"));
        std::fs::create_dir_all(home.join(".trogonai-agent")).expect("a scratch profile is writable");
        std::fs::create_dir_all(home.join("workspace")).expect("a scratch workspace is writable");
        std::fs::write(
            home.join(".trogonai-agent/settings.json"),
            r#"{"context":false,"session_titles":false,"permission_mode":"ask","models":{"gateway":"acme/original-model"},"notifications":{"turn_end":false,"attention_required":false,"max":false}}"#,
        )
        .expect("scratch settings are writable");
        // The agent ignores a profile that group or others can write, which is
        // what a umask of 002 would leave here.
        for (path, mode) in [
            (home.clone(), 0o700),
            (home.join(".trogonai-agent"), 0o700),
            (home.join(".trogonai-agent/settings.json"), 0o600),
        ] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                .expect("the scratch profile can be made private");
        }
        let home = home.canonicalize().expect("the scratch home exists");
        let socket = PathBuf::from(format!("/tmp/trogonai-tmux-{unique}"));
        std::fs::write(home.join("tmux.conf"), "set -g remain-on-exit on\nset -g status off\n")
            .expect("the isolated tmux configuration is writable");
        let mut server = Self {
            socket,
            home: home.clone(),
            pane: String::new(),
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
            &format!("{} tui", tui_binary::path()),
        ]);
        server.pane = server.tmux(&["display-message", "-p", "#{pane_id}"]);
        server.wait_for_screen("the composer", |screen| screen.contains('┃'));
        Some(server)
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

    fn submit(&self, text: &str) {
        self.tmux(&["send-keys", "-t", &self.pane, "-l", text]);
        self.wait_for_screen("the draft", |screen| screen.contains(text));
        self.tmux(&["send-keys", "-t", &self.pane, "Enter"]);
    }

    fn press(&self, key: &str) {
        self.tmux(&["send-keys", "-t", &self.pane, key]);
    }

    fn open_picker(&self) {
        self.press("C-p");
        sleep(PICKER_SETTLE);
    }

    fn close_picker(&self) {
        self.press("Escape");
        sleep(PICKER_SETTLE);
    }

    fn pick(&self, query: &str) {
        self.tmux(&["send-keys", "-t", &self.pane, "-l", query]);
        sleep(PICKER_SETTLE);
        self.press("Enter");
    }
}

impl Drop for TmuxTrogonai {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .arg("kill-server")
            .output();
        let _ = std::fs::remove_file(&self.socket);
        remove_scratch(&self.home);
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
fn a_failed_catalog_retries_in_the_background_without_stalling_prompts() {
    let gateway = ScriptedGateway::new(|number| match number {
        1 => CatalogReply::Unavailable,
        _ => CatalogReply::Hold,
    });
    let Some(trogonai) = TmuxTrogonai::start("retry", &gateway) else {
        return;
    };
    wait_for("the startup catalog request", || gateway.catalog_requests() == 1);

    sleep(PAST_REOPEN_FLOOR);
    trogonai.open_picker();
    wait_for("the background catalog retry", || gateway.catalog_requests() == 2);
    trogonai.close_picker();

    trogonai.submit("First prompt.");
    trogonai.wait_for_screen("the first answer", |screen| screen.contains("CATALOG_FIXTURE_ANSWER"));
    trogonai.submit("Second prompt.");
    trogonai.wait_for_screen("the second answer", |screen| {
        screen.matches("CATALOG_FIXTURE_ANSWER").count() >= 2
    });
    assert_eq!(
        gateway.catalog_requests(),
        2,
        "prompts join the retry already in flight"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn opening_the_picker_shows_a_model_released_mid_session_with_one_extra_request() {
    let released = Arc::new(AtomicBool::new(false));
    let published = Arc::clone(&released);
    let gateway = ScriptedGateway::new(move |_| {
        if published.load(Ordering::SeqCst) {
            CatalogReply::Models(vec!["acme/released-model", "acme/original-model", "acme/second-model"])
        } else {
            CatalogReply::Models(vec!["acme/original-model", "acme/second-model"])
        }
    });
    let Some(trogonai) = TmuxTrogonai::start("picker", &gateway) else {
        return;
    };
    wait_for("the startup catalog request", || gateway.catalog_requests() >= 1);
    sleep(PAST_REOPEN_FLOOR);
    let after_startup = gateway.catalog_requests();

    released.store(true, Ordering::SeqCst);
    trogonai.open_picker();
    wait_for("the picker to revalidate the catalog", || {
        gateway.catalog_requests() == after_startup + 1
    });
    trogonai.wait_for_screen("the released model in the picker", |screen| {
        screen.contains("acme/released-model")
    });
    trogonai.close_picker();
    trogonai.open_picker();
    trogonai.wait_for_screen("the picker again", |screen| screen.contains("acme/released-model"));
    assert_eq!(
        gateway.catalog_requests(),
        after_startup + 1,
        "reopening right away reuses the catalog it just fetched"
    );

    trogonai.pick("released");
    trogonai.wait_for_screen("the released model to be chosen", |screen| {
        screen.contains("ask · released-model")
    });
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn a_prompt_uses_a_failed_catalogs_retry_without_blocking_the_native_ui() {
    struct ReleaseCatalog(Arc<AtomicBool>);
    impl Drop for ReleaseCatalog {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let released = Arc::new(AtomicBool::new(false));
    let response_gate = Arc::clone(&released);
    let armed = Arc::new(AtomicBool::new(false));
    let retry_armed = Arc::clone(&armed);
    let gateway = ScriptedGateway::new(move |_| {
        if retry_armed.load(Ordering::SeqCst) {
            CatalogReply::GatedLimitedModels(Arc::clone(&response_gate))
        } else {
            CatalogReply::Unavailable
        }
    });
    let _release_on_panic = ReleaseCatalog(Arc::clone(&released));
    let Some(trogonai) = TmuxTrogonai::start("retry-request-limits", &gateway) else {
        return;
    };
    wait_for("the startup model catalog request", || gateway.catalog_requests() >= 1);
    wait_for("the failed catalog after credential resolution", || {
        trogonai.press("C-p");
        trogonai.wait_for_screen("the failed model catalog", |screen| {
            screen.contains("Could not reach AI Gateway; trogonai retries automatically.")
        });
        let authenticated = gateway.catalog_authenticated.load(Ordering::SeqCst);
        trogonai.press("Escape");
        trogonai.wait_for_screen("the composer after closing the failed picker", |screen| {
            !screen.lines().any(|line| line.starts_with("Models ")) && screen.contains('┃')
        });
        authenticated
    });
    let failed_requests = gateway.catalog_requests();
    armed.store(true, Ordering::SeqCst);
    wait_for("an eligible native picker retry", || {
        if gateway.catalog_requests() > failed_requests {
            return true;
        }
        trogonai.press("C-p");
        trogonai.wait_for_screen("the catalog picker", |screen| {
            screen.lines().any(|line| line.starts_with("Models "))
        });
        trogonai.press("Escape");
        trogonai.wait_for_screen("the composer after closing the picker", |screen| {
            !screen.lines().any(|line| line.starts_with("Models ")) && screen.contains('┃')
        });
        gateway.catalog_requests() > failed_requests
    });
    assert_eq!(gateway.catalog_requests(), failed_requests + 1);
    trogonai.submit("Use the retried model catalog for this request.");
    trogonai.wait_for_screen("the running turn", |screen| screen.contains("Thinking"));
    eprintln!(
        "native Thinking observed at {}ms",
        gateway.started.elapsed().as_millis()
    );
    trogonai.submit("/status");
    trogonai.wait_for_screen("the responsive Status panel during catalog resolution", |screen| {
        screen.lines().any(|line| line.trim() == "Status")
    });
    eprintln!(
        "native Status observed before release at {}ms",
        gateway.started.elapsed().as_millis()
    );
    assert!(
        gateway.chat_requests().is_empty(),
        "the held retry has not yet supplied request limits"
    );
    released.store(true, Ordering::SeqCst);
    trogonai.press("Escape");
    trogonai.wait_for_screen("the answer after catalog publication", |screen| {
        screen.contains("CATALOG_FIXTURE_ANSWER")
    });
    let requests = gateway.chat_requests();
    assert_eq!(requests.len(), 1, "the prompt must send exactly once");
    assert_eq!(
        requests[0]["maxOutputTokens"], 8192,
        "the first native request uses the retried catalog's bounded output limit"
    );
    assert_eq!(
        gateway.catalog_requests(),
        failed_requests + 1,
        "prompt resolution joins the active retry"
    );
}
