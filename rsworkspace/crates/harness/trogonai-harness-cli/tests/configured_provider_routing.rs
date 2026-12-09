//! Native configured-route regression with non-loopback network denied.

#![cfg(target_os = "macos")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::sync::atomic::AtomicBool;

#[path = "support/private_modes.rs"]
mod private_modes;

const NETWORK_POLICY: &str =
    r#"(version 1) (allow default) (deny network-outbound) (allow network-outbound (remote ip "localhost:*"))"#;
const WAIT: Duration = Duration::from_secs(8);
static NEXT_PROFILE: AtomicU64 = AtomicU64::new(0);

struct Profile(PathBuf);

impl Profile {
    fn new() -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "trogonai-configured-route-{stamp}-{}",
            NEXT_PROFILE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        let path = path.canonicalize().expect("the scratch home was just created");
        private_modes::create_private_dir_all(path.join(".trogonai-agent")).unwrap();
        let path = path.canonicalize().unwrap();
        Self(path)
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sandboxed(program: &str) -> Command {
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command.args(["-p", NETWORK_POLICY, program]);
    command
}

fn read_request(mut stream: &TcpStream) -> (String, Value) {
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut buffer = Vec::new();
    let mut byte = [0; 1];
    while !buffer.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        buffer.push(byte[0]);
        assert!(buffer.len() < 64 * 1024);
    }
    let header = String::from_utf8(buffer).unwrap();
    let length = header
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap())
        })
        .unwrap();
    assert!(length < 4 * 1024 * 1024);
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    (header, serde_json::from_slice(&body).unwrap())
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn assert_native_ask_route(authenticated: bool) {
    let denied = sandboxed("/usr/bin/python3")
        .args(["-c", "import errno,socket; s=socket.socket(); s.settimeout(0.5); code=s.connect_ex(('203.0.113.1',1)); assert code in (errno.EPERM,errno.EACCES)"])
        .output().unwrap();
    assert!(
        denied.status.success(),
        "the isolation gate did not prove non-loopback network denial: status={:?} stdout={} stderr={}",
        denied.status.code(),
        String::from_utf8_lossy(&denied.stdout),
        String::from_utf8_lossy(&denied.stderr)
    );

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let fixture = std::thread::spawn(move || {
        let deadline = Instant::now() + WAIT;
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let request = read_request(&stream);
                    let body = concat!(
                        "data: {\"id\":\"wire\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"TROGONAI_CONFIGURED_ROUTE_OK\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"wire\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                    return Some(request);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return None,
                Err(error) => panic!("fixture accept failed: {error}"),
            }
        }
    });
    let profile = Profile::new();
    let settings = json!({
        "provider":"wire", "models":{"wire":"wire/model"}, "session_titles":false,
        "providers":{"wire":{"protocol":"openai-chat-completions","base_url":format!("http://{address}/v1"),"auth":if authenticated { json!({"type":"bearer","env":"TROGONAI_CONFIGURED_LOOPBACK_KEY"}) } else { json!({"type":"none"}) },"tool_choice_mode":"send"}}
    });
    private_modes::write_private(profile.0.join(".trogonai-agent/settings.json"), settings.to_string()).unwrap();
    let mut child = sandboxed(env!("CARGO_BIN_EXE_trogonai-agent"))
        .args([
            "ask",
            "--json",
            "--no-save",
            "--timeout",
            "3000",
            "Reply with the route marker without tools.",
        ])
        .env_clear()
        .env("HOME", &profile.0)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("SHELL", "/bin/sh")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_CONFIGURED_LOOPBACK_KEY", "loopback-only")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_BENCH", "1")
        .current_dir(&profile.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + WAIT;
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("native configured ask did not settle before deadline");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    let (headers, body) = fixture.join().unwrap().unwrap_or_else(|| {
        panic!(
            "native ask never contacted the bound configured endpoint: status={:?} stdout={} stderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert!(headers.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
    if authenticated {
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("authorization: bearer loopback-only\r\n")
        );
    } else {
        assert!(!headers.to_ascii_lowercase().contains("authorization:"));
    }
    assert_eq!(body["model"], "wire/model");
    assert_eq!(body["stream"], true);
    assert!(output.status.success(), "native configured ask returned a failure");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(result.to_string().contains("TROGONAI_CONFIGURED_ROUTE_OK"));
}

#[test]
fn native_ask_uses_the_bound_configured_chat_completions_endpoint_not_gateway() {
    assert_native_ask_route(true);
}

#[test]
fn native_ask_accepts_a_bound_no_auth_configured_route_without_a_bearer() {
    assert_native_ask_route(false);
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn a_native_ask_retries_a_cut_connection_without_leaving_a_token_request_open() {
    let denied = sandboxed("/usr/bin/python3")
        .args(["-c", "import errno,socket; s=socket.socket(); s.settimeout(0.5); code=s.connect_ex(('203.0.113.1',1)); assert code in (errno.EPERM,errno.EACCES)"])
        .output().unwrap();
    assert!(
        denied.status.success(),
        "the isolated native retry test needs non-loopback denial"
    );

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&stopped);
    let fixture = std::thread::spawn(move || {
        let deadline = Instant::now() + WAIT;
        let mut requests = Vec::new();
        while requests.len() < 2 && !stop.load(Ordering::SeqCst) && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    requests.push(read_request(&stream));
                    if requests.len() == 1 {
                        drop(stream);
                        continue;
                    }
                    let body = concat!(
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"TROGONAI_TRANSPORT_RETRY_OK\"}}]}\n\n",
                        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("fixture accept failed: {error}"),
            }
        }
        requests
    });
    let profile = Profile::new();
    private_modes::write_private(
        profile.0.join(".trogonai-agent/settings.json"),
        json!({
            "provider":"wire", "models":{"wire":"wire/model"},
            "context":false, "session_titles":false,
            "providers":{"wire":{"protocol":"openai-chat-completions","base_url":format!("http://{address}/v1"),"auth":{"type":"none"}}}
        }).to_string(),
    ).unwrap();
    let mut child = sandboxed(env!("CARGO_BIN_EXE_trogonai-agent"))
        .args([
            "ask",
            "--json",
            "--no-save",
            "--timeout",
            "5000",
            "Reply with the recovery marker without tools.",
        ])
        .env_clear()
        .env("HOME", &profile.0)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("SHELL", "/bin/sh")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_BENCH", "1")
        .current_dir(&profile.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + WAIT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("native configured transport retry did not settle before deadline");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    stopped.store(true, Ordering::SeqCst);
    let requests = fixture.join().unwrap();
    assert!(
        output.status.success(),
        "native ask must recover after a real connection cut: requests={} status={:?} stdout={} stderr={}",
        requests.len(),
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(requests.len(), 2);
    for (headers, body) in requests {
        assert!(headers.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
        assert!(!headers.to_ascii_lowercase().contains("authorization:"));
        assert_eq!(body["model"], "wire/model");
        assert_eq!(body["stream"], true);
    }
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["exit_code"], 0);
    assert_eq!(result["output"], "TROGONAI_TRANSPORT_RETRY_OK");
    assert_eq!(result["model"], "wire/model");
    assert_eq!(result["steps"], 0);
    assert_eq!(result["tool_calls"], json!([]));
    // The cut request and the one that answered are one model call: a retry is a
    // second request, not a second call.
    assert_eq!(
        result["model_calls"],
        json!({"total": 1, "requests": 2, "by_purpose": {"agent": 1}})
    );
}

struct AcpChild(std::process::Child);

impl Drop for AcpChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn acp_response(frames: &mpsc::Receiver<Value>, id: u64) -> Value {
    let deadline = Instant::now() + WAIT;
    loop {
        let frame = frames
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("ACP must answer while the client withholds further input");
        if frame["id"] == id && frame.get("method").is_none() {
            return frame;
        }
    }
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn a_native_acp_prompt_completes_without_an_extra_client_frame_or_stdin_eof() {
    let denied = sandboxed("/usr/bin/python3").args(["-c", "import errno,socket; s=socket.socket(); s.settimeout(0.5); code=s.connect_ex(('203.0.113.1',1)); assert code in (errno.EPERM,errno.EACCES)"]).output().unwrap();
    assert!(
        denied.status.success(),
        "the isolated native ACP test needs non-loopback denial"
    );
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&stopped);
    let fixture = std::thread::spawn(move || {
        let mut requests = Vec::new();
        let deadline = Instant::now() + WAIT;
        while !stop.load(Ordering::SeqCst) && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    requests.push(read_request(&stream));
                    let body = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"TROGONAI_ACP_CONFIGURED_OK\"}}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) => panic!("fixture accept failed: {error}"),
            }
        }
        requests
    });
    let profile = Profile::new();
    private_modes::write_private(profile.0.join(".trogonai-agent/settings.json"), json!({"provider":"wire", "models":{"wire":"wire/model"}, "context":false, "session_titles":false, "providers":{"wire":{"protocol":"openai-chat-completions","base_url":format!("http://{address}/v1"),"auth":{"type":"none"}}}}).to_string()).unwrap();
    let mut child = AcpChild(
        sandboxed(env!("CARGO_BIN_EXE_trogonai-agent"))
            .args(["acp", "--model", "wire/model"])
            .env_clear()
            .env("HOME", &profile.0)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("SHELL", "/bin/sh")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .env("TROGONAI_AGENT_BENCH", "1")
            .current_dir(&profile.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut input = child.0.stdin.take().unwrap();
    let errors = child.0.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(errors).lines() {
            eprintln!("controlled ACP process: {}", line.unwrap());
        }
    });
    let output = child.0.stdout.take().unwrap();
    let (sender, frames) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            let frame: Value = serde_json::from_str(&line.unwrap()).unwrap();
            if sender.send(frame).is_err() {
                break;
            }
        }
    });
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})
    )
    .unwrap();
    input.flush().unwrap();
    let initialized = acp_response(&frames, 1);
    assert!(
        initialized.get("error").is_none(),
        "controlled initialization failed: {initialized}"
    );
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":profile.0,"mcpServers":[]}})
    )
    .unwrap();
    input.flush().unwrap();
    let created = acp_response(&frames, 2);
    let session = created["result"]["sessionId"].as_str().unwrap();
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":session,"prompt":[{"type":"text","text":"Reply without tools."}]}})).unwrap();
    input.flush().unwrap();
    let prompted = acp_response(&frames, 3);
    assert_eq!(prompted["result"]["stopReason"], "end_turn");
    drop(input);
    let deadline = Instant::now() + WAIT;
    while child.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "ACP EOF must shut down");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(child.0.wait().unwrap().success());
    stopped.store(true, Ordering::SeqCst);
    let requests = fixture.join().unwrap();
    assert!(!requests.is_empty());
    for (header, body) in requests {
        assert!(!header.to_ascii_lowercase().contains("authorization:"));
        assert_eq!(body["model"], "wire/model");
    }
}

fn answering_with_usage(
    listener: TcpListener,
    stop: Arc<std::sync::atomic::AtomicBool>,
) -> std::thread::JoinHandle<Vec<String>> {
    std::thread::spawn(move || {
        let mut answered = Vec::new();
        let deadline = Instant::now() + WAIT;
        while !stop.load(Ordering::SeqCst) && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let (header, _) = read_request(&stream);
                    let body = concat!(
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"TROGONAI_LOCAL_USAGE_OK\"}}]}\n\n",
                        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":3,\"total_tokens\":13}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                    answered.push(header.lines().next().unwrap_or_default().to_owned());
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("fixture accept failed: {error}"),
            }
        }
        answered
    })
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn trogonai_in(profile: &Profile, args: &[&str]) -> Command {
    let mut command = sandboxed(env!("CARGO_BIN_EXE_trogonai-agent"));
    command
        .args(args)
        .env_clear()
        .env("HOME", &profile.0)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("SHELL", "/bin/sh")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_CONFIGURED_LOOPBACK_KEY", "loopback-only")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_BENCH", "1")
        .current_dir(&profile.0);
    command
}

fn profile_for(address: std::net::SocketAddr) -> Profile {
    let profile = Profile::new();
    private_modes::write_private(
        profile.0.join(".trogonai-agent/settings.json"),
        json!({
            "provider":"wire", "models":{"wire":"wire/model"},
            "context":false, "session_titles":false,
            "providers":{"wire":{"protocol":"openai-chat-completions","base_url":format!("http://{address}/v1"),"auth":{"type":"bearer","env":"TROGONAI_CONFIGURED_LOOPBACK_KEY"}}}
        })
        .to_string(),
    )
    .unwrap();
    profile
}

fn recorded_usage(profile: &Profile) -> Value {
    let output = trogonai_in(profile, &["usage", "--json"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "trogonai-agent usage failed: status={:?} stdout={} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn assert_one_recorded_answer(usage: &Value) {
    assert_eq!(usage["source"], "local", "{usage}");
    assert_eq!(usage["status"], "ready", "{usage}");
    assert_eq!(usage["totals"]["request_count"], 1, "{usage}");
    assert_eq!(usage["totals"]["input_tokens"], 10, "{usage}");
    assert_eq!(usage["totals"]["output_tokens"], 3, "{usage}");
    assert_eq!(usage["models"][0]["model"], "wire/model", "{usage}");
}

#[test]
fn trogonai_usage_shows_what_a_native_ask_on_a_configured_provider_recorded() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fixture = answering_with_usage(listener, Arc::clone(&stopped));
    let profile = profile_for(address);

    let output = trogonai_in(
        &profile,
        &[
            "ask",
            "--json",
            "--no-save",
            "--timeout",
            "5000",
            "Reply without tools.",
        ],
    )
    .stdin(Stdio::null())
    .output()
    .unwrap();
    stopped.store(true, Ordering::SeqCst);
    assert_eq!(fixture.join().unwrap().len(), 1);
    assert!(
        output.status.success(),
        "native ask failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        result["model_calls"],
        json!({"total": 1, "requests": 1, "by_purpose": {"agent": 1}})
    );

    assert_one_recorded_answer(&recorded_usage(&profile));
}

#[test]
fn trogonai_usage_shows_what_an_acp_prompt_on_a_configured_provider_recorded() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fixture = answering_with_usage(listener, Arc::clone(&stopped));
    let profile = profile_for(address);
    let mut child = AcpChild(
        trogonai_in(&profile, &["acp", "--model", "wire/model"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut input = child.0.stdin.take().unwrap();
    let output = child.0.stdout.take().unwrap();
    let (sender, frames) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            let frame: Value = serde_json::from_str(&line.unwrap()).unwrap();
            if sender.send(frame).is_err() {
                break;
            }
        }
    });
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})
    )
    .unwrap();
    input.flush().unwrap();
    acp_response(&frames, 1);
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":profile.0,"mcpServers":[]}})
    )
    .unwrap();
    input.flush().unwrap();
    let created = acp_response(&frames, 2);
    let session = created["result"]["sessionId"].as_str().unwrap();
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":session,"prompt":[{"type":"text","text":"Reply without tools."}]}})).unwrap();
    input.flush().unwrap();
    assert_eq!(acp_response(&frames, 3)["result"]["stopReason"], "end_turn");
    drop(input);
    assert!(child.0.wait().unwrap().success());
    stopped.store(true, Ordering::SeqCst);
    assert!(!fixture.join().unwrap().is_empty());

    assert_one_recorded_answer(&recorded_usage(&profile));
}
