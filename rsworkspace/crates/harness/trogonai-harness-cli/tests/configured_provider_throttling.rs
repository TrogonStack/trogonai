//! A configured OpenAI-compatible provider that throttles, driven through the real binary against a loopback server:
//! a throttle reported inside a 200 stream is waited out, and a rate limit that resets hours away pauses the run
//! after one request instead of spending the prompt's requests on refusals. An in-stream error with no code the
//! runtime can classify still ends the run unretried, but says what the provider said.

#![cfg(unix)]

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;

#[path = "support/private_modes.rs"]
mod private_modes;

const WAIT: Duration = Duration::from_secs(10);
const MARKER: &str = "TROGONAI_THROTTLE_RECOVERED";

/// One scripted answer: the status line, extra header lines, and the body.
struct Reply {
    status: &'static str,
    headers: String,
    content_type: &'static str,
    body: String,
}

impl Reply {
    fn answer() -> Self {
        Self {
            status: "200 OK",
            headers: String::new(),
            content_type: "text/event-stream",
            body: format!(
                concat!(
                    "data: {{\"id\":\"gen-2\",\"model\":\"some/model:free\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":\"{}\"}},\"finish_reason\":null}}]}}\n\n",
                    "data: {{\"id\":\"gen-2\",\"model\":\"some/model:free\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n",
                    "data: [DONE]\n\n"
                ),
                MARKER
            ),
        }
    }

    /// A 200 whose stream reports that the model behind the router was throttled.
    fn throttled_mid_stream() -> Self {
        Self {
            status: "200 OK",
            headers: String::new(),
            content_type: "text/event-stream",
            body: concat!(
                ": ROUTER PROCESSING\n\n",
                "data: {\"id\":\"gen-1\",\"model\":\"some/model:free\",\"error\":{\"code\":429,\"message\":\"some/model:free is temporarily rate-limited upstream\"},\"choices\":[{\"index\":0,\"delta\":{\"content\":\"\"},\"finish_reason\":\"error\"}]}\n\n",
            )
            .to_owned(),
        }
    }

    /// A 200 whose stream reports an error carrying `error`, with no other framing.
    fn in_stream_error(error: serde_json::Value) -> Self {
        Self {
            status: "200 OK",
            headers: String::new(),
            content_type: "text/event-stream",
            body: format!("data: {}\n\n", json!({ "error": error })),
        }
    }

    /// A 429 whose limit lifts `wait` from now.
    fn rate_limited_until(wait: Duration) -> Self {
        let reset = SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + wait;
        Self {
            status: "429 Too Many Requests",
            headers: format!("X-RateLimit-Reset: {}\r\n", reset.as_millis()),
            content_type: "application/json",
            body: r#"{"error":{"code":429,"message":"Rate limit exceeded: free-models-per-day"}}"#.to_owned(),
        }
    }
}

/// A loopback provider that answers each chat completions request with the
/// next scripted reply, and the last one again once the script runs out.
struct Router {
    origin: String,
    posts: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Router {
    fn start(script: Vec<Reply>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let posts = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&posts);
        let script = Mutex::new(VecDeque::from(script));
        let worker = thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let (mut socket, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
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
                let reply = if head.starts_with("post /v1/chat/completions ") {
                    counted.fetch_add(1, Ordering::SeqCst);
                    let mut script = script.lock().unwrap();
                    if script.len() > 1 {
                        script.pop_front().unwrap()
                    } else {
                        let last = script.front().unwrap();
                        Reply {
                            status: last.status,
                            headers: last.headers.clone(),
                            content_type: last.content_type,
                            body: last.body.clone(),
                        }
                    }
                } else {
                    Reply {
                        status: "404 Not Found",
                        headers: String::new(),
                        content_type: "application/json",
                        body: "{}".to_owned(),
                    }
                };
                let _ = write!(
                    socket,
                    "HTTP/1.1 {}\r\n{}Content-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.status,
                    reply.headers,
                    reply.content_type,
                    reply.body.len(),
                    reply.body
                );
            }
        });
        Self {
            origin,
            posts,
            stop,
            worker: Some(worker),
        }
    }

    fn posts(&self) -> usize {
        self.posts.load(Ordering::SeqCst)
    }
}

impl Drop for Router {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

struct Profile(PathBuf);

impl Profile {
    fn on(router: &Router) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "trogonai-throttle-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        private_modes::create_private_dir_all(path.join(".trogonai-agent")).unwrap();
        let path = path.canonicalize().unwrap();
        let settings = json!({
            "provider": "router",
            "models": {"router": "router/free"},
            "context": false,
            "session_titles": false,
            "providers": {"router": {
                "protocol": "openai-chat-completions",
                "base_url": format!("{}/v1", router.origin),
                "auth": {"type": "bearer", "env": "LOOPBACK_ROUTER_KEY"},
            }},
        });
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
    fn ask(&self, prompt: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_trogonai-agent"))
            .args(["ask", "--json", "--no-save", "--timeout", "8000", prompt])
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("SHELL", "/bin/sh")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("LOOPBACK_ROUTER_KEY", "sk-loopback-only")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .env("TROGONAI_AGENT_BENCH", "1")
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn said(output: &Output) -> String {
    format!(
        "status={:?}\nstdout={}\nstderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn a_native_ask_recovers_from_an_in_stream_rate_limit() {
    let router = Router::start(vec![Reply::throttled_mid_stream(), Reply::answer()]);
    let profile = Profile::on(&router);

    let output = profile.ask("Reply with the marker without tools.");

    assert!(output.status.success(), "{}", said(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(MARKER),
        "{}",
        said(&output)
    );
    assert_eq!(router.posts(), 2, "{}", said(&output));
}

#[test]
fn a_native_ask_pauses_when_the_rate_limit_resets_tomorrow() {
    let router = Router::start(vec![Reply::rate_limited_until(Duration::from_secs(20 * 60 * 60))]);
    let profile = Profile::on(&router);

    let output = profile.ask("Reply with the marker without tools.");

    // Asking again before the reset would only be refused again.
    assert_eq!(router.posts(), 1, "{}", said(&output));
    assert!(!output.status.success(), "{}", said(&output));
    let result: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{}", said(&output)));
    let recovery = &result["recovery"];
    assert_eq!(recovery["state"], "paused", "{}", said(&output));
    assert_eq!(recovery["cause"], "rate_limited", "{}", said(&output));
    assert_eq!(recovery["required_action"], "continue_later", "{}", said(&output));
}

#[test]
fn a_native_ask_stops_on_an_uncoded_in_stream_error_and_says_what_the_provider_said() {
    let router = Router::start(vec![Reply::in_stream_error(
        json!({"message": "something went wrong for sk-loopback-only"}),
    )]);
    let profile = Profile::on(&router);

    let output = profile.ask("Reply with the marker without tools.");

    // An error nobody named is not retried: asking again could repeat a
    // request the provider will never accept.
    assert_eq!(router.posts(), 1, "{}", said(&output));
    assert_eq!(output.status.code(), Some(4), "{}", said(&output));
    let result: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{}", said(&output)));
    let recovery = &result["recovery"];
    assert_eq!(recovery["state"], "failed", "{}", said(&output));
    assert_eq!(recovery["kind"], "terminal_provider_error", "{}", said(&output));
    let message = recovery["message"].as_str().unwrap_or_default();
    assert!(message.contains("something went wrong"), "{}", said(&output));
    assert!(!said(&output).contains("sk-loopback-only"), "{}", said(&output));
}
