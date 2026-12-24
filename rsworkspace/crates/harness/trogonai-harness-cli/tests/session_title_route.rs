//! A session on a configured provider spends no model call on its title and
//! never sends one to the hosted gateway, driven through the real binary
//! against loopback stand-ins for both the configured provider and the
//! hosted gateway.

#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/private_modes.rs"]
mod private_modes;

const WAIT: Duration = Duration::from_secs(10);
const KEY: &str = "configured-loopback-only";
const MODEL: &str = "wire/model";
const MARKER: &str = "TROGONAI_TITLE_ROUTE_OK";

struct Profile(PathBuf);

impl Profile {
    fn new(settings: &Value) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "trogonai-title-route-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        private_modes::create_private_dir_all(path.join(".trogonai-agent")).unwrap();
        let path = path.canonicalize().unwrap();
        private_modes::write_private(path.join(".trogonai-agent/settings.json"), settings.to_string()).unwrap();
        Self(path)
    }

    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
        )
    )]
    fn ask(&self, gateway: &str, prompt: &str) -> Output {
        Command::new(agent_binary::path())
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("SHELL", "/bin/sh")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .env("TROGONAI_AGENT_BENCH", "1")
            .env("TROGONAI_AGENT_GATEWAY_BASE_URL", gateway)
            .env("WIRE_KEY", KEY)
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .args(["ask", "--json", "--timeout", "8000", prompt])
            .output()
            .unwrap()
    }

    /// The title saved beside the one session this profile holds.
    fn saved_title(&self) -> Option<String> {
        let sessions = self.0.join(".trogonai-agent/sessions");
        let display = std::fs::read_dir(sessions)
            .ok()?
            .flatten()
            .map(|entry| entry.path().join("display.json"))
            .find(|display| display.is_file())?;
        let display: Value = serde_json::from_str(&std::fs::read_to_string(display).ok()?).ok()?;
        display["title"].as_str().map(str::to_owned)
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One request a stand-in received: its lowercased head and its JSON body.
type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// A chat-completions stand-in that answers every request with `MARKER` until
/// `done` is set or the deadline passes.
fn serve_provider(done: Arc<Mutex<bool>>) -> (String, thread::JoinHandle<()>, Seen) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&seen);
    let worker = thread::spawn(move || {
        let deadline = Instant::now() + WAIT;
        while !*done.lock().unwrap() && Instant::now() < deadline {
            let mut socket = match listener.accept() {
                Ok((socket, _)) => socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(_) => return,
            };
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(WAIT)).unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                if socket.read_exact(&mut byte).is_err() {
                    break;
                }
                request.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&request).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    (name == "content-length").then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            let mut payload = vec![0; length];
            let _ = socket.read_exact(&mut payload);
            captured
                .lock()
                .unwrap()
                .push((head, serde_json::from_slice(&payload).unwrap_or(Value::Null)));
            let body = format!(
                concat!(
                    "data: {{\"id\":\"gen\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{}\"}},\"finish_reason\":null}}]}}\n\n",
                    "data: {{\"id\":\"gen\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n",
                    "data: [DONE]\n\n"
                ),
                MARKER
            );
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (origin, worker, seen)
}

/// A hosted-gateway stand-in that notes any connection and closes it at once.
fn watch_gateway(done: Arc<Mutex<bool>>) -> (String, thread::JoinHandle<()>, Arc<Mutex<bool>>) {
    let gateway = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    gateway.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", gateway.local_addr().unwrap());
    let reached = Arc::new(Mutex::new(false));
    let noted = Arc::clone(&reached);
    let watcher = thread::spawn(move || {
        while !*done.lock().unwrap() {
            if gateway.accept().is_ok() {
                *noted.lock().unwrap() = true;
            }
            thread::sleep(Duration::from_millis(5));
        }
    });
    (origin, watcher, reached)
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key == name).then(|| value.trim())
    })
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_configured_session_spends_no_title_call_and_never_reaches_the_gateway() {
    let done = Arc::new(Mutex::new(false));
    let (provider, server, seen) = serve_provider(Arc::clone(&done));
    let (gateway, watcher, reached) = watch_gateway(Arc::clone(&done));
    let profile = Profile::new(&json!({
        "provider": "wire",
        "models": {"wire": MODEL},
        "context": false,
        "providers": {"wire": {
            "protocol": "openai-chat-completions",
            "base_url": format!("{provider}/v1"),
            "auth": {"type": "bearer", "env": "WIRE_KEY"},
        }},
    }));

    let output = profile.ask(&gateway, "Reply with the marker.");
    *done.lock().unwrap() = true;
    server.join().unwrap();
    watcher.join().unwrap();

    assert!(
        output.status.success(),
        "{}{}",
        text(&output.stderr),
        text(&output.stdout)
    );
    assert!(
        !*reached.lock().unwrap(),
        "the title request reached the hosted gateway, carrying the configured provider's key"
    );
    let requests = seen.lock().unwrap().clone();
    // Only the turn: a configured provider has no title model, so the session
    // keeps the title taken from its first prompt.
    assert_eq!(requests.len(), 1, "{requests:?}");
    for (head, body) in &requests {
        assert!(head.starts_with("post /v1/chat/completions "), "{head}");
        assert_eq!(header(head, "authorization"), Some(format!("bearer {KEY}").as_str()));
        assert_eq!(body["model"], MODEL, "{body}");
    }
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        result["model_calls"]["by_purpose"]["title"].as_u64().unwrap_or(0),
        0,
        "{result}"
    );
    assert_ne!(profile.saved_title().as_deref(), Some(MARKER));
}

#[test]
fn a_configured_session_with_titles_off_sends_no_title_request() {
    let done = Arc::new(Mutex::new(false));
    let (provider, server, seen) = serve_provider(Arc::clone(&done));
    let (gateway, watcher, reached) = watch_gateway(Arc::clone(&done));
    let profile = Profile::new(&json!({
        "provider": "wire",
        "models": {"wire": MODEL},
        "context": false,
        "session_titles": false,
        "providers": {"wire": {
            "protocol": "openai-chat-completions",
            "base_url": format!("{provider}/v1"),
            "auth": {"type": "bearer", "env": "WIRE_KEY"},
        }},
    }));

    let output = profile.ask(&gateway, "Reply with the marker.");
    *done.lock().unwrap() = true;
    server.join().unwrap();
    watcher.join().unwrap();

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(!*reached.lock().unwrap());
    assert_eq!(seen.lock().unwrap().len(), 1, "only the turn was asked");
}
