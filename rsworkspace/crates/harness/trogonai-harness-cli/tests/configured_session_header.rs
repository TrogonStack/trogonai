//! A configured provider that names a session header is sent the
//! conversation's id on each turn, and the agent's name, through the real
//! binary.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{ErrorKind, Read, Write};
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
const MARKER: &str = "TROGONAI_SESSION_HEADER_OK";

struct Profile(PathBuf);

impl Profile {
    fn new(settings: Value) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "trogonai-session-header-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        private_modes::create_private_dir_all(path.join(".trogonai-agent")).unwrap();
        let path = path.canonicalize().unwrap();
        private_modes::write_private(path.join(".trogonai-agent/settings.json"), settings.to_string()).unwrap();
        Self(path)
    }

    /// The agent, with nothing of the test runner's environment and every
    /// variable in `keys` set.
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
        )
    )]
    fn run(&self, args: &[&str], keys: &[(&str, &str)]) -> Output {
        Command::new(agent_binary::path())
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("SHELL", "/bin/sh")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .env("TROGONAI_AGENT_BENCH", "1")
            .envs(keys.iter().copied())
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A loopback chat completions endpoint that answers once and keeps the
/// request head it was sent. It gives up when nothing connects within
/// `patience`, leaving the captured head empty.
fn serve_one_answer(patience: Duration) -> (String, thread::JoinHandle<()>, Arc<Mutex<Option<String>>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(None));
    let captured = Arc::clone(&seen);
    let worker = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + patience;
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                Err(error) => panic!("accepting the agent's connection failed: {error}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(WAIT)).unwrap();
        let mut request = Vec::new();
        let mut byte = [0];
        while !request.ends_with(b"\r\n\r\n") {
            socket.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        let head = String::from_utf8(request).unwrap().to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                (name == "content-length").then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        let mut payload = vec![0; length];
        socket.read_exact(&mut payload).unwrap();
        *captured.lock().unwrap() = Some(head);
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
    });
    (origin, worker, seen)
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key == name).then(|| value.trim())
    })
}

#[test]
fn an_ask_through_a_configured_provider_sends_its_session_header() {
    let (origin, worker, seen) = serve_one_answer(WAIT);
    let profile = Profile::new(json!({
        "provider": "router",
        "models": {"router": "router/model"},
        "context": false,
        "session_titles": false,
        "providers": {"router": {
            "protocol": "openai-chat-completions",
            "base_url": format!("{origin}/v1"),
            "auth": {"type": "bearer", "env": "ROUTER_TOKEN"},
            "session_header": "x-opencode-session",
        }},
    }));

    let output = profile.run(
        &["ask", "--json", "--timeout", "8000", "Reply with the marker."],
        &[("ROUTER_TOKEN", "router-only")],
    );

    assert!(output.status.success(), "{}: {}", output.status, text(&output.stderr));
    worker.join().unwrap();
    assert!(text(&output.stdout).contains(MARKER), "{}", text(&output.stdout));
    let head = seen
        .lock()
        .unwrap()
        .clone()
        .expect("the turn reached the declared endpoint");
    let session = header(&head, "x-opencode-session").unwrap_or_default();
    assert!(!session.is_empty(), "no conversation id was sent: {head}");
    let agent = header(&head, "user-agent").unwrap_or_default();
    assert!(agent.starts_with("trogonai/"), "{head}");
}

#[test]
fn an_endpoint_nobody_connects_to_stops_waiting() {
    let (_origin, worker, seen) = serve_one_answer(Duration::from_millis(100));
    let started = Instant::now();

    worker.join().unwrap();

    assert!(started.elapsed() < WAIT, "the endpoint kept waiting for a connection");
    assert!(seen.lock().unwrap().is_none());
}
