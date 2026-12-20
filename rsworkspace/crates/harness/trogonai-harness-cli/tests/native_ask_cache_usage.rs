//! Native ask JSON preserves the cache counters a gateway actually reports.
#![allow(clippy::panic, clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use terminal_acceptance_tests::private_modes;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests::Profile;

struct Gateway {
    origin: String,
    requests: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Gateway {
    fn new(usage: Value) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&requests);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut headers = Vec::new();
                let mut byte = [0];
                while !headers.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    headers.push(byte[0]);
                    assert!(headers.len() < 64 * 1024, "bounded request headers");
                }
                let headers = String::from_utf8(headers).unwrap();
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                assert!(length <= 1024 * 1024, "bounded request body");
                let mut payload = vec![0; length];
                stream.read_exact(&mut payload).unwrap();
                let (content_type, body) = if headers.starts_with("POST ") {
                    count.fetch_add(1, Ordering::SeqCst);
                    let request: Value = serde_json::from_slice(&payload).unwrap();
                    assert!(request["prompt"].is_array(), "{request}");
                    (
                        "text/event-stream",
                        format!(
                            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                            json!({"type":"text-delta","id":"t1","delta":"reported"}),
                            json!({"type":"finish","finishReason":{"unified":"stop"},"usage":usage})
                        ),
                    )
                } else {
                    ("application/json", json!({"data":[{"id":"rust/fixture1","name":"Fixture","type":"language","owned_by":"fixture","tags":["tool-use"]}]}).to_string())
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        Self {
            origin,
            requests,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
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
fn ask_usage(read: Option<u64>, write: Option<u64>) -> Value {
    let mut usage = json!({"inputTokens":{"total":130},"outputTokens":{"total":25}});
    if let Some(read) = read {
        usage["inputTokens"]["cacheRead"] = json!(read);
    }
    if let Some(write) = write {
        usage["inputTokens"]["cacheWrite"] = json!(write);
    }
    let gateway = Gateway::new(usage);
    let profile = Profile::new("ask-cache-usage", None, false);
    private_modes::write_private(
        profile.home().join(".trogonai-agent/settings.json"),
        json!({
            "models":{"gateway":"rust/fixture1"},"context":false,"session_titles":false
        })
        .to_string(),
    )
    .unwrap();
    let mut child = Command::new(agent_binary::path())
        .args(["ask", "--json", "--timeout", "8000", "Answer once."])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("SHELL", "/bin/sh")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_BENCH", "1")
        .env("TROGONAI_AGENT_GATEWAY_BASE_URL", &gateway.origin)
        .env("AI_GATEWAY_API_KEY", "fixture-token")
        .current_dir(profile.workspace())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let output = thread::scope(|scope| {
        let stdout = scope.spawn(move || {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let stderr = scope.spawn(move || {
            let mut bytes = Vec::new();
            stderr.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                break child.wait().unwrap();
            }
            thread::sleep(Duration::from_millis(10));
        };
        std::process::Output {
            status,
            stdout: stdout.join().unwrap(),
            stderr: stderr.join().unwrap(),
        }
    });
    assert!(
        output.status.success(),
        "stderr={} stdout={}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["output"], "reported");
    assert_eq!(gateway.requests.load(Ordering::SeqCst), 1);
    assert_eq!(result["usage"]["input_tokens"], 130);
    assert_eq!(result["usage"]["output_tokens"], 25);
    result["usage"].clone()
}

#[test]
fn absent_cache_counts_are_not_invented_in_native_ask_json() {
    let usage = ask_usage(None, None);
    assert!(usage.get("cache_read_tokens").is_none(), "{usage}");
    assert!(usage.get("cache_write_tokens").is_none(), "{usage}");
}

#[test]
fn reported_zero_cache_counts_survive_native_ask_json() {
    let usage = ask_usage(Some(0), Some(0));
    assert_eq!(usage.get("cache_read_tokens"), Some(&json!(0)), "{usage}");
    assert_eq!(usage.get("cache_write_tokens"), Some(&json!(0)), "{usage}");
}

#[test]
fn reported_cache_counts_survive_native_ask_json() {
    let usage = ask_usage(Some(20), Some(10));
    assert_eq!(usage.get("cache_read_tokens"), Some(&json!(20)), "{usage}");
    assert_eq!(usage.get("cache_write_tokens"), Some(&json!(10)), "{usage}");
}

#[test]
fn a_reported_write_count_does_not_invent_a_read_count() {
    let usage = ask_usage(None, Some(10));
    assert_eq!(usage.get("cache_write_tokens"), Some(&json!(10)), "{usage}");
    assert!(usage.get("cache_read_tokens").is_none(), "{usage}");
}

#[test]
fn a_reported_read_count_does_not_invent_a_write_count() {
    let usage = ask_usage(Some(20), None);
    assert_eq!(usage.get("cache_read_tokens"), Some(&json!(20)), "{usage}");
    assert!(usage.get("cache_write_tokens").is_none(), "{usage}");
}
