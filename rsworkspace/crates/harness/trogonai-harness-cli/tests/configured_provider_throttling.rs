//! A configured OpenAI-compatible provider that throttles, driven through the real binary against a loopback server:
//! a throttle reported inside a 200 stream is waited out, and a rate limit that resets hours away pauses the run
//! after one request instead of spending the prompt's requests on refusals. A concurrency limit is waited out for
//! as long as the provider asks, and a spend cap ends the run after one request. An in-stream error with no code the
//! runtime can classify still ends the run unretried, but says what the provider said. A request whose outcome is
//! unknown is sent again unless the provider says to stop, including a stream whose body ends cleanly before it
//! says it has finished.

#![cfg(unix)]
#![allow(clippy::panic, clippy::unwrap_used)]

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

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/private_modes.rs"]
mod private_modes;

const WAIT: Duration = Duration::from_secs(10);
const MARKER: &str = "TROGONAI_THROTTLE_RECOVERED";

/// One scripted answer: the status line, extra header lines, and the body.
#[derive(Clone)]
struct Reply {
    status: &'static str,
    headers: String,
    content_type: &'static str,
    body: String,
    /// How much of the body is sent before the connection is dropped, when it
    /// is. Nothing at all, not even the status line, when that is zero.
    hang_up_after: Option<usize>,
}

impl Reply {
    fn answer() -> Self {
        Self {
            hang_up_after: None,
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
            hang_up_after: None,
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
            hang_up_after: None,
            status: "200 OK",
            headers: String::new(),
            content_type: "text/event-stream",
            body: format!("data: {}\n\n", json!({ "error": error })),
        }
    }

    /// An answer cut off by the connection once `sent` bytes of it are out.
    fn hung_up_after(sent: usize) -> Self {
        Self {
            hang_up_after: Some(sent),
            ..Self::answer()
        }
    }

    /// A whole, correctly framed `body` that stops before the stream says it
    /// has finished, as a gateway that cuts the stream short sends.
    fn ending(body: &str) -> Self {
        Self {
            body: body.to_owned(),
            ..Self::answer()
        }
    }

    fn refusal(status: &'static str) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: r#"{"error":{"message":"something broke"}}"#.to_owned(),
            ..Self::answer()
        }
    }

    /// A 429 with the given extra header lines and JSON body.
    fn too_many_requests(headers: &str, body: &str) -> Self {
        Self {
            hang_up_after: None,
            status: "429 Too Many Requests",
            headers: headers.to_owned(),
            content_type: "application/json",
            body: body.to_owned(),
        }
    }

    /// A 429 whose limit lifts `wait` from now.
    fn rate_limited_until(wait: Duration) -> Self {
        let reset = SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + wait;
        Self::too_many_requests(
            &format!("X-RateLimit-Reset: {}\r\n", reset.as_millis()),
            r#"{"error":{"code":429,"message":"Rate limit exceeded: free-models-per-day"}}"#,
        )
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
                        script.front().unwrap().clone()
                    }
                } else {
                    Reply {
                        hang_up_after: None,
                        status: "404 Not Found",
                        headers: String::new(),
                        content_type: "application/json",
                        body: "{}".to_owned(),
                    }
                };
                let sent = match reply.hang_up_after {
                    Some(0) => continue,
                    Some(sent) => &reply.body[..sent],
                    None => &reply.body,
                };
                let _ = write!(
                    socket,
                    "HTTP/1.1 {}\r\n{}Content-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.status,
                    reply.headers,
                    reply.content_type,
                    reply.body.len(),
                    sent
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
        Self::declaring(router, &json!({}))
    }

    /// A profile whose provider also carries `settings`.
    fn declaring(router: &Router, settings: &serde_json::Value) -> Self {
        let mut provider = json!({
            "protocol": "openai-chat-completions",
            "base_url": format!("{}/v1", router.origin),
            "auth": {"type": "bearer", "env": "LOOPBACK_ROUTER_KEY"},
        });
        provider
            .as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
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
            "providers": {"router": provider},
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
        Command::new(agent_binary::path())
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
fn a_native_ask_waits_out_a_concurrency_limit_for_as_long_as_the_provider_asks() {
    let busy = Reply::too_many_requests(
        "Retry-After: 1\r\n",
        r#"{"error":{"message":"Concurrent requests limit exceeded for model 'some/model:free'","code":"rate_limit_exceeded"}}"#,
    );
    let router = Router::start(vec![busy.clone(), busy, Reply::answer()]);
    let profile = Profile::on(&router);

    let output = profile.ask("Reply with the marker without tools.");

    assert!(output.status.success(), "{}", said(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(MARKER),
        "{}",
        said(&output)
    );
    assert_eq!(router.posts(), 3, "{}", said(&output));
}

#[test]
fn a_native_ask_stops_at_once_when_the_account_is_over_its_spend_limit() {
    for body in [
        r#"{"error":{"message":"You have exceeded your organization spend limit.","code":"organization_spend_limit_exceeded"}}"#,
        r#"{"type":"error","error":{"type":"rate_limit_error","message":"Spend limit reached.","details":{"error_code":"enforced_spend_limit_reached"}}}"#,
    ] {
        let router = Router::start(vec![Reply::too_many_requests("", body)]);
        let profile = Profile::on(&router);

        let output = profile.ask("Reply with the marker without tools.");

        // No wait clears a spend cap, so the first refusal is the answer.
        assert_eq!(router.posts(), 1, "{body}\n{}", said(&output));
        assert!(!output.status.success(), "{body}\n{}", said(&output));
    }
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

/// Every way a request can fail with its fate unknown, and a name for each.
fn unknown_outcomes() -> Vec<(&'static str, Reply)> {
    let body = Reply::answer().body;
    vec![
        ("no answer", Reply::hung_up_after(0)),
        ("partial text", Reply::hung_up_after(body.find("\n\n").unwrap() + 2)),
        (
            "finished but unterminated",
            Reply::hung_up_after(body.find("data: [DONE]").unwrap()),
        ),
        (
            "closed before any text",
            Reply::ending(concat!(
                "data: {\"id\":\"gen-2\",\"model\":\"some/model:free\",",
                "\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\n"
            )),
        ),
        (
            "closed after partial text",
            Reply::ending(&body[..body.find("\n\n").unwrap() + 2]),
        ),
        ("500", Reply::refusal("500 Internal Server Error")),
        ("502", Reply::refusal("502 Bad Gateway")),
        ("503", Reply::refusal("503 Service Unavailable")),
        ("504", Reply::refusal("504 Gateway Timeout")),
        (
            "in-stream server error",
            Reply::in_stream_error(json!({"code": 502, "message": "upstream went away"})),
        ),
    ]
}

/// Asks once per unknown outcome, all at the same time, and hands `check` the
/// name of each, how many requests it took, and what came of it.
fn ask_through_each(settings: &serde_json::Value, check: impl Fn(&str, usize, &Output) + Sync) {
    thread::scope(|scope| {
        for (name, reply) in unknown_outcomes() {
            let check = &check;
            scope.spawn(move || {
                let router = Router::start(vec![reply, Reply::answer()]);
                let output = Profile::declaring(&router, settings).ask("Reply with the marker without tools.");
                check(name, router.posts(), &output);
            });
        }
    });
}

#[test]
fn a_native_ask_recovers_from_an_unknown_outcome_by_default() {
    ask_through_each(&json!({}), |name, posts, output| {
        assert_eq!(posts, 2, "{name}: {}", said(output));
        assert!(output.status.success(), "{name}: {}", said(output));
    });
}

#[test]
fn a_native_ask_never_repeats_an_unknown_outcome_when_told_to_stop() {
    ask_through_each(&json!({"unknown_outcome": "stop"}), |name, posts, output| {
        assert_eq!(posts, 1, "{name}: {}", said(output));
        assert!(!output.status.success(), "{name}: {}", said(output));
        let result: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{name}: {}", said(output)));
        let message = result["recovery"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("may already have processed this request"),
            "{name}: {}",
            said(output)
        );
    });
}

#[test]
fn a_native_ask_told_to_stop_does_not_call_a_refusal_an_unknown_outcome() {
    for status in ["402 Payment Required", "404 Not Found", "422 Unprocessable Content"] {
        let router = Router::start(vec![Reply::refusal(status)]);
        let output = Profile::declaring(&router, &json!({"unknown_outcome": "stop"})).ask("Reply without tools.");

        assert_eq!(router.posts(), 1, "{status}: {}", said(&output));
        assert!(
            !said(&output).contains("may already have processed"),
            "{status}: {}",
            said(&output)
        );
    }
}

#[test]
fn a_native_ask_told_to_stop_still_waits_out_a_rate_limit() {
    let router = Router::start(vec![Reply::throttled_mid_stream(), Reply::answer()]);
    let profile = Profile::declaring(&router, &json!({"unknown_outcome": "stop"}));

    let output = profile.ask("Reply with the marker without tools.");

    assert_eq!(router.posts(), 2, "{}", said(&output));
    assert!(output.status.success(), "{}", said(&output));
}
