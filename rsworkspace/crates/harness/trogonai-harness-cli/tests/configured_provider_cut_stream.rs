//! A configured OpenAI Responses provider whose connection closes cleanly
//! before the stream's terminal event, driven through the real binary against
//! a loopback server. The provider may already have served such a request, so
//! it is an unknown outcome: sent again by default, and never sent again when
//! the provider says to stop.

#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

#[path = "support/private_modes.rs"]
mod private_modes;

const WAIT: Duration = Duration::from_secs(10);
const MODEL: &str = "gpt-loopback-6";
const MARKER: &str = "TROGONAI_CUT_STREAM_RECOVERED";

fn sse(events: &[Value]) -> String {
    events.iter().map(|event| format!("data: {event}\n\n")).collect()
}

/// What a request receives: the stream opened and then cut, with no length to
/// tell the client anything is missing, or the whole answer.
#[derive(Clone, Copy)]
enum Reply {
    Cut,
    Answer,
}

impl Reply {
    fn body(self) -> String {
        let created = json!({"type": "response.created",
                             "response": {"id": "resp_cut", "status": "in_progress", "output": []}});
        match self {
            Self::Cut => sse(&[created]),
            Self::Answer => {
                let message = json!({"id": "msg_cut", "type": "message", "role": "assistant",
                                     "status": "completed",
                                     "content": [{"type": "output_text", "text": MARKER, "annotations": []}]});
                sse(&[
                    created,
                    json!({"type": "response.output_item.added", "output_index": 0,
                           "item": {"id": "msg_cut", "type": "message", "role": "assistant",
                                    "status": "in_progress", "content": []}}),
                    json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0,
                           "item_id": "msg_cut", "delta": MARKER}),
                    json!({"type": "response.output_item.done", "output_index": 0, "item": message}),
                    json!({"type": "response.completed",
                           "response": {"id": "resp_cut", "status": "completed", "output": [message],
                                        "usage": {"input_tokens": 10, "output_tokens": 1}}}),
                ])
            }
        }
    }
}

/// A loopback Responses endpoint answering each request with the next scripted
/// reply, and the last one again once the script runs out.
struct Server {
    origin: String,
    posts: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn start(script: Vec<Reply>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let posts = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&posts);
        let script = Mutex::new(script);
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
                if !head.starts_with("post /v1/responses ") {
                    let _ = write!(
                        socket,
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                    );
                    continue;
                }
                let index = counted.fetch_add(1, Ordering::SeqCst);
                let reply = {
                    let script = script.lock().unwrap();
                    script[index.min(script.len() - 1)]
                };
                // No length: the body ends where the connection does, so a cut
                // reads as a clean end of the stream rather than a short one.
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{}",
                    reply.body()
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

impl Drop for Server {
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
    /// A profile whose Responses provider also carries `settings`.
    fn declaring(server: &Server, settings: &Value) -> Self {
        let mut provider = json!({
            "protocol": "openai-responses",
            "base_url": format!("{}/v1", server.origin),
            "auth": {"type": "bearer", "env": "LOOPBACK_OPENAI_KEY"},
        });
        provider
            .as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "trogonai-cut-stream-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        private_modes::create_private_dir_all(path.join(".trogonai-agent")).unwrap();
        let path = path.canonicalize().unwrap();
        let settings = json!({
            "provider": "openai",
            "models": {"openai": MODEL},
            "context": false,
            "session_titles": false,
            "providers": {"openai": provider},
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
    fn ask(&self) -> Output {
        Command::new(env!("CARGO_BIN_EXE_trogonai-agent"))
            .args([
                "ask",
                "--json",
                "--no-save",
                "--timeout",
                "8000",
                "Reply with the marker without tools.",
            ])
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("SHELL", "/bin/sh")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("LOOPBACK_OPENAI_KEY", "sk-loopback-only")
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
fn a_responses_stream_cut_before_its_terminal_event_is_sent_again_and_answers() {
    let server = Server::start(vec![Reply::Cut, Reply::Answer]);

    let output = Profile::declaring(&server, &json!({})).ask();

    assert_eq!(server.posts(), 2, "{}", said(&output));
    assert!(output.status.success(), "{}", said(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(MARKER),
        "{}",
        said(&output)
    );
}

#[test]
fn a_responses_stream_cut_before_its_terminal_event_is_not_sent_again_when_told_to_stop() {
    let server = Server::start(vec![Reply::Cut, Reply::Answer]);

    let output = Profile::declaring(&server, &json!({"unknown_outcome": "stop"})).ask();

    assert_eq!(server.posts(), 1, "{}", said(&output));
    assert!(!output.status.success(), "{}", said(&output));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{}", said(&output)));
    let message = result["recovery"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("may already have processed this request"),
        "{}",
        said(&output)
    );
    assert!(
        message.contains("responses stream ended before completion"),
        "{}",
        said(&output)
    );
}
