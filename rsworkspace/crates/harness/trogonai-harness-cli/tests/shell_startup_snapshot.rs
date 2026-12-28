//! A real `trogonai-agent ask` against a loopback model, with the person's shell startup
//! files in an isolated home: what a captured startup leaves behind reaches
//! commands and nothing else, and a capture that cannot be kept is announced
//! once.
//!
//! Which shell runs a user-profile command is the account's login shell, so
//! both bash and zsh read the same startup lines here.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::sync::mpsc;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/private_modes.rs"]
mod private_modes;

/// Startup lines that end the first shell to read them, the capture, before
/// it can report anything, and let every later shell through.
const CAPTURED_ONCE_THEN_KEPT_OUT: &str =
    "echo run >> \"$HOME/startup-runs\"\n[ -e \"$HOME/captured-once\" ] || { : > \"$HOME/captured-once\"; exit 3; }\n";
const WAIT: Duration = Duration::from_secs(20);
static NEXT_HOME: AtomicU64 = AtomicU64::new(0);

struct Home(PathBuf);

impl Home {
    fn with_startup(rc: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "trogonai-shell-snapshot-{stamp}-{}",
            NEXT_HOME.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        let path = path.canonicalize().unwrap();
        private_modes::create_private_dir_all(path.join(".trogonai-agent")).unwrap();
        std::fs::write(
            path.join(".bash_profile"),
            format!(
                "unset BASH_ENV\nshopt -q login_shell || return 0\nexport HOME={}\n. \"$HOME/.bashrc\"\n",
                trogonai_harness_permissions::shell_invocation::shell_word(path.to_str().unwrap())
            ),
        )
        .unwrap();
        std::fs::write(path.join(".bashrc"), rc).unwrap();
        std::fs::write(
            path.join(".zshenv"),
            format!(
                "export HOME={}\nunsetopt GLOBAL_RCS\n",
                trogonai_harness_permissions::shell_invocation::shell_word(path.to_str().unwrap())
            ),
        )
        .unwrap();
        std::fs::write(path.join(".zshrc"), rc).unwrap();
        Self(path)
    }

    fn startup_runs(&self) -> usize {
        std::fs::read_to_string(self.0.join("startup-runs"))
            .map(|runs| runs.lines().count())
            .unwrap_or(0)
    }

    fn files_holding(&self, needle: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![self.0.clone()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(&directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if !path.ends_with(".bashrc")
                    && !path.ends_with(".zshrc")
                    && std::fs::read(&path)
                        .unwrap()
                        .windows(needle.len())
                        .any(|window| window == needle.as_bytes())
                {
                    found.push(path);
                }
            }
        }
        found
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A model that asks for each of `commands` to be run, one turn at a time,
/// then answers, keeping every request it was sent.
struct Model {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    stopped: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Model {
    fn running(commands: &[&str]) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(AtomicBool::new(false));
        let commands: Vec<String> = commands.iter().map(|&command| command.to_owned()).collect();
        let (seen, stop) = (Arc::clone(&requests), Arc::clone(&stopped));
        let thread = std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let request = read_request(&stream);
                        let next = request.get("tools").map(|_| tool_results(&request).len());
                        seen.lock().unwrap().push(request);
                        let (delta, finish) = match next.and_then(|turn| commands.get(turn)) {
                            Some(command) => (
                                json!({"tool_calls":[{"index":0,"id":format!("run-{}", next.unwrap_or_default()),"type":"function","function":{"name":"shell","arguments":json!({"action":"run","command":command}).to_string()}}]}),
                                "tool_calls",
                            ),
                            None => (json!({"content":"TROGONAI_SNAPSHOT_DONE"}), "stop"),
                        };
                        let body = format!(
                            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                            json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                            json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]})
                        );
                        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("model accept failed: {error}"),
                }
            }
        });
        Self {
            url,
            requests,
            stopped,
            thread: Some(thread),
        }
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }

    /// The last request of the conversation the commands were run in, the
    /// one that carries every command's result.
    fn last_turn(&self) -> Value {
        self.requests()
            .into_iter()
            .rev()
            .find(|request| request.get("tools").is_some())
            .expect("the conversation reached the model")
    }
}

impl Drop for Model {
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

fn read_request(mut stream: &TcpStream) -> Value {
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut header = Vec::new();
    let mut byte = [0; 1];
    while !header.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        header.push(byte[0]);
    }
    let length = String::from_utf8(header)
        .unwrap()
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap())
        })
        .unwrap();
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn configure(home: &Home, model: &Model) {
    private_modes::write_private(
        home.0.join(".trogonai-agent/settings.json"),
        json!({
            "provider":"wire","models":{"wire":"wire/model"},"context":false,"session_titles":false,
            "permission_mode":"yolo",
            "providers":{"wire":{"protocol":"openai-chat-completions","base_url":model.url,"auth":{"type":"none"},"tool_choice_mode":"send","model_metadata":{"wire/model":{"context_window":65536,"max_output_tokens":4096,"supports_tool_use":true}}}}
        })
        .to_string(),
    )
    .unwrap();
}

fn trogonai(home: &Home, args: &[&str]) -> Command {
    let mut command = Command::new(agent_binary::path());
    command
        .args(args)
        .env_clear()
        .env("HOME", &home.0)
        .env("BASH_ENV", home.0.join(".bash_profile"))
        .env("ZDOTDIR", &home.0)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("SHELL", "/bin/bash")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_BENCH", "1")
        .current_dir(&home.0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn ask(home: &Home, model: &Model) -> Output {
    configure(home, model);
    let mut child = trogonai(home, &["ask", "--json", "--yolo", "Run the commands."])
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + WAIT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!(
                "trogonai-agent ask did not settle: stderr={}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "trogonai-agent ask failed: status={:?} stdout={} stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn tool_results(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| match &message["content"] {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .collect()
}

fn sentinel() -> String {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("trogonaisentinel{stamp:x}")
}

fn has_bash() -> bool {
    Path::new("/bin/bash").exists()
}

#[test]
fn a_startup_secret_reaches_replayed_commands_but_no_provider_request_session_or_output() {
    if !has_bash() {
        return;
    }
    let secret = sentinel();
    let home = Home::with_startup(&format!(
        "echo run >> \"$HOME/startup-runs\"\nexport TROGONAI_STARTUP_SECRET={secret}\n"
    ));
    let probe = "printf 'secret-length=%s\\n' \"${#TROGONAI_STARTUP_SECRET}\"";
    let model = Model::running(&[probe, probe]);
    let output = ask(&home, &model);

    let requests = model.requests();
    let results = tool_results(&model.last_turn());
    let expected = format!("secret-length={}", secret.len());
    assert_eq!(results.len(), 2);
    assert!(
        results.iter().all(|result| result.contains(&expected)),
        "every command saw the captured export: {results:?}"
    );
    assert_eq!(home.startup_runs(), 1, "both commands replayed one capture");
    for request in &requests {
        assert!(!request.to_string().contains(&secret));
    }
    assert!(!String::from_utf8_lossy(&output.stdout).contains(&secret));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(&secret));
    let sessions = home.files_holding("secret-length=");
    assert!(
        !sessions.is_empty(),
        "the run was saved, so the leak check covers a real session"
    );
    assert_eq!(home.files_holding(&secret), Vec::<PathBuf>::new());
}

#[test]
fn a_user_profile_command_with_a_quoting_error_carries_rewrite_guidance() {
    if !has_bash() {
        return;
    }
    let home = Home::with_startup("");
    let model = Model::running(&["echo \"oops"]);
    let output = ask(&home, &model);

    let results = tool_results(&model.last_turn());
    assert_eq!(results.len(), 1);
    let snapshot = results[0]
        .strip_prefix("Tool error: ")
        .expect("Chat Completions must mark the shell parse failure");
    let result: Value = serde_json::from_str(snapshot).expect("the failed command returns a shell snapshot");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("shell snapshot unavailable"), "{stderr}");
    assert!(
        result["output_delta"]
            .as_str()
            .is_some_and(|delta| delta.contains("(eval):1:") || delta.contains("/dev/fd/0: eval:")),
        "{result}"
    );
    assert!(
        result["retry_guidance"]
            .as_str()
            .is_some_and(|guidance| guidance.contains("The shell could not parse this command")),
        "{result}"
    );
}

#[test]
fn a_capture_that_cannot_be_kept_is_announced_once_on_stderr_and_once_to_the_model() {
    if !has_bash() {
        return;
    }
    let home = Home::with_startup(CAPTURED_ONCE_THEN_KEPT_OUT);
    let model = Model::running(&["printf 'first\\n'", "printf 'second\\n'"]);
    let output = ask(&home, &model);

    let stderr = String::from_utf8_lossy(&output.stderr);
    let notices: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("trogonai-agent ask: warning: shell snapshot unavailable"))
        .collect();
    assert_eq!(notices.len(), 1, "stderr: {stderr}");
    assert!(notices[0].ends_with("startup files run for every command"));

    let results = tool_results(&model.last_turn());
    assert_eq!(results.len(), 2);
    let first: Value = serde_json::from_str(&results[0]).unwrap();
    let second: Value = serde_json::from_str(&results[1]).unwrap();
    assert!(
        first["notice"]
            .as_str()
            .is_some_and(|notice| notice.starts_with("shell snapshot unavailable")),
        "{first}"
    );
    assert!(second.get("notice").is_none(), "{second}");
    assert_eq!(first["output_delta"], "first\n");
    assert_eq!(second["output_delta"], "second\n");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("trogonai-agent ask: warning"));
}

#[test]
fn an_acp_client_sees_the_fallback_notice_on_the_affected_tool_update_only() {
    if !has_bash() {
        return;
    }
    let home = Home::with_startup(CAPTURED_ONCE_THEN_KEPT_OUT);
    let model = Model::running(&["printf 'first\\n'", "printf 'second\\n'"]);
    configure(&home, &model);
    let mut child = trogonai(&home, &["acp", "--model", "wire/model"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, frames) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if sender.send(serde_json::from_str(&line).unwrap()).is_err() {
                break;
            }
        }
    });
    let mut seen = Vec::new();
    let mut respond = |input: &mut std::process::ChildStdin, id: u64, method: &str, params: Value| {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        input.flush().unwrap();
        let deadline = Instant::now() + WAIT;
        loop {
            let frame = frames
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("ACP answers before the deadline");
            if frame["id"] == id && frame.get("method").is_none() {
                assert!(frame.get("error").is_none(), "{method} failed: {frame}");
                return frame;
            }
            seen.push(frame);
        }
    };
    respond(
        &mut input,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    );
    let created = respond(&mut input, 2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let prompted = respond(
        &mut input,
        3,
        "session/prompt",
        json!({"sessionId":session,"prompt":[{"type":"text","text":"Run the commands."}]}),
    );
    assert_eq!(prompted["result"]["stopReason"], "end_turn");
    drop(input);
    let _ = child.wait();

    let updates: Vec<String> = seen
        .iter()
        .filter(|frame| frame["params"]["update"]["sessionUpdate"] == "tool_call_update")
        .map(|frame| frame["params"]["update"].to_string())
        .collect();
    let noticed: Vec<&String> = updates
        .iter()
        .filter(|update| update.contains("shell snapshot unavailable"))
        .collect();
    assert_eq!(noticed.len(), 1, "{updates:#?}");
    assert!(noticed[0].contains(r#""toolCallId":"run-0""#), "{}", noticed[0]);
    let results = tool_results(&model.last_turn());
    assert_eq!(results.len(), 2);
}
