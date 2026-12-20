//! The built-in `opencode` and `opencode-go` providers, driven through the
//! real binary: selectable once a model is named, keyed from
//! `OPENCODE_API_KEY`, and, when the id is declared, sent to the declared
//! endpoint with the conversation's session header and a model listing.

#![cfg(unix)]
#![allow(clippy::panic, clippy::unwrap_used)]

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
const KEY: &str = "oc_sk_loopback_only";
const MARKER: &str = "TROGONAI_OPENCODE_ROUTE_OK";

struct Profile(PathBuf);

impl Profile {
    fn new(settings: Value) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "trogonai-opencode-{}-{stamp}-{}",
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

    fn saved(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.0.join(".trogonai-agent/settings.json")).unwrap()).unwrap()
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

#[test]
fn selecting_opencode_go_without_a_model_explains_how_to_choose_one() {
    let profile = Profile::new(json!({}));

    let refused = profile.run(&["provider", "opencode-go"], &[]);
    assert!(!refused.status.success());
    let stderr = text(&refused.stderr);
    assert!(
        stderr.contains("trogonai-agent provider opencode-go <model>"),
        "{stderr}"
    );
    assert!(
        profile.saved().get("provider").is_none(),
        "nothing is selected without a model"
    );
}

#[test]
fn selecting_an_opencode_provider_with_a_model_saves_both() {
    for id in ["opencode", "opencode-go"] {
        let profile = Profile::new(json!({}));

        // No key yet, so nobody is asked: the model is kept, and the
        // person is told it was not checked.
        let selected = profile.run(&["provider", id, "kimi-k3"], &[]);
        assert!(selected.status.success(), "{}", text(&selected.stderr));
        assert!(text(&selected.stdout).contains(&format!("Provider set to {id}.")));
        let stderr = text(&selected.stderr);
        assert!(stderr.contains("saved unchecked"), "{stderr}");
        assert!(stderr.contains("no key yet"), "{stderr}");
        let saved = profile.saved();
        assert_eq!(saved["provider"], id);
        assert_eq!(saved["models"][id], "kimi-k3");
        assert!(
            saved.get("providers").is_none(),
            "a built-in provider is never written to settings: {saved}"
        );
    }
}

#[test]
fn the_opencode_providers_read_their_key_from_the_environment() {
    let profile = Profile::new(json!({
        "provider": "opencode-go",
        "models": {"opencode-go": "kimi-k3"},
    }));

    let without = text(&profile.run(&["doctor"], &[]).stdout);
    assert!(without.contains("auth=missing"), "{without}");
    assert!(without.contains("OPENCODE_API_KEY"), "{without}");

    let with = text(&profile.run(&["doctor"], &[("OPENCODE_API_KEY", KEY)]).stdout);
    assert!(with.contains("auth=configured provider"), "{with}");
    assert!(with.contains("model=kimi-k3"), "{with}");
    assert!(!with.contains(KEY), "a key must never be printed");
}

/// A loopback OpenCode stand-in: answers `GET /v1/models` with a listing and
/// `POST /v1/chat/completions` with one streamed answer, keeping each request
/// head, until it has answered a request whose head starts with `last`.
fn serve_opencode(last: &'static str) -> (String, thread::JoinHandle<()>, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&seen);
    let worker = thread::spawn(move || {
        let deadline = Instant::now() + WAIT;
        loop {
            let mut socket = match listener.accept() {
                Ok((socket, _)) => socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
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
            captured.lock().unwrap().push(head.clone());
            let (kind, body) = if head.starts_with("get /v1/usage ") {
                (
                    "application/json",
                    json!({"usage": {
                        "rolling": {"status": "ok", "percent": 30, "resetsAt": "2099-01-01T05:00:00.000Z"},
                        "weekly": {"status": "rate-limited", "percent": 100, "resetsAt": "2099-01-05T00:00:00.000Z"},
                        "monthly": {"status": "ok", "percent": 50, "resetsAt": "2099-02-01T00:00:00.000Z"}
                    }})
                    .to_string(),
                )
            } else if head.starts_with("get /v1/models ") {
                (
                    "application/json",
                    json!({"object": "list", "data": [
                        {"id": "kimi-k3", "type": "chat", "name": "Kimi K3",
                         "capabilities": {"tools": {"supported": true}},
                         "limit": {"context": 262144, "output": 32768}},
                        {"id": "embed-1", "type": "embedding"}
                    ]})
                    .to_string(),
                )
            } else {
                (
                    "text/event-stream",
                    format!(
                        concat!(
                            "data: {{\"id\":\"gen\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{}\"}},\"finish_reason\":null}}]}}\n\n",
                            "data: {{\"id\":\"gen\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n",
                            // What OpenCode puts on the final usage chunk: the
                            // amount charged, and who paid it.
                            "data: {{\"id\":\"gen\",\"choices\":[],\"usage\":{{\"prompt_tokens\":1200,\"completion_tokens\":300,\"cost\":0.00412,\"opencode\":{{\"billing_source\":\"balance\"}}}}}}\n\n",
                            "data: [DONE]\n\n"
                        ),
                        MARKER
                    ),
                )
            };
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            if head.starts_with(last) {
                return;
            }
        }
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
fn a_declared_opencode_go_is_sent_the_session_and_asked_for_its_models() {
    let (origin, worker, seen) = serve_opencode("post ");
    let profile = Profile::new(json!({
        "provider": "opencode-go",
        "models": {"opencode-go": "kimi-k3"},
        "context": false,
        "session_titles": false,
        "providers": {"opencode-go": {
            "protocol": "openai-chat-completions",
            "base_url": format!("{origin}/v1"),
            "auth": {"type": "bearer", "env": "PROXY_TOKEN"},
            "list_models": true,
            "session_header": "x-opencode-session",
        }},
    }));

    let output = profile.run(
        &["ask", "--json", "--timeout", "8000", "Reply with the marker."],
        &[("PROXY_TOKEN", "proxy-only"), ("OPENCODE_API_KEY", KEY)],
    );
    worker.join().unwrap();

    assert!(
        output.status.success(),
        "{}{}",
        text(&output.stderr),
        text(&output.stdout)
    );
    assert!(text(&output.stdout).contains(MARKER), "{}", text(&output.stdout));
    let heads = seen.lock().unwrap().clone();
    // The listing describes the model before the turn, so the turn is
    // sized by the provider's own limits.
    assert!(
        heads.iter().any(|head| head.starts_with("get /v1/models ")),
        "{heads:?}"
    );
    let turn = heads
        .iter()
        .find(|head| head.starts_with("post /v1/chat/completions "))
        .unwrap_or_else(|| panic!("the turn reached the declared endpoint: {heads:?}"));
    assert_eq!(header(turn, "authorization"), Some("bearer proxy-only"));
    assert!(
        header(turn, "x-opencode-session").is_some_and(|session| !session.is_empty()),
        "{turn}"
    );
    assert!(
        header(turn, "user-agent").is_some_and(|agent| agent.starts_with("trogonai/")),
        "{turn}"
    );
    assert!(
        heads.iter().all(|head| !head.contains(&KEY.to_ascii_lowercase())),
        "the declaration replaces the built-in, key and all"
    );
}

/// Settings that point `opencode-go` at the loopback stand-in.
fn declared_opencode_go(origin: &str) -> Value {
    json!({
        "providers": {"opencode-go": {
            "protocol": "openai-chat-completions",
            "base_url": format!("{origin}/v1"),
            "auth": {"type": "bearer", "env": "PROXY_TOKEN"},
            "list_models": true,
            "session_header": "x-opencode-session",
        }},
    })
}

#[test]
fn a_model_the_provider_lists_is_saved() {
    let (origin, worker, seen) = serve_opencode("get /v1/models ");
    let profile = Profile::new(declared_opencode_go(&origin));

    let selected = profile.run(
        &["provider", "opencode-go", "kimi-k3"],
        &[("PROXY_TOKEN", "proxy-only")],
    );
    worker.join().unwrap();

    assert!(selected.status.success(), "{}", text(&selected.stderr));
    assert!(
        !text(&selected.stderr).contains("unchecked"),
        "{}",
        text(&selected.stderr)
    );
    assert_eq!(profile.saved()["models"]["opencode-go"], "kimi-k3");
    let heads = seen.lock().unwrap().clone();
    let listing = heads
        .iter()
        .find(|head| head.starts_with("get /v1/models "))
        .unwrap_or_else(|| panic!("the model was checked against the listing: {heads:?}"));
    assert_eq!(header(listing, "authorization"), Some("bearer proxy-only"));
}

#[test]
fn a_model_the_provider_does_not_list_is_refused_and_nothing_is_saved() {
    // `embed-1` is listed, but not as a chat model.
    for model in ["not-a-model", "embed-1"] {
        let (origin, worker, _seen) = serve_opencode("get /v1/models ");
        let profile = Profile::new(declared_opencode_go(&origin));

        let refused = profile.run(&["provider", "opencode-go", model], &[("PROXY_TOKEN", "proxy-only")]);
        worker.join().unwrap();

        assert!(!refused.status.success(), "{model}");
        let stderr = text(&refused.stderr);
        assert!(
            stderr.contains(&format!("{model} is not a model opencode-go serves")),
            "{stderr}"
        );
        assert!(stderr.contains("trogonai-agent models"), "{stderr}");
        let saved = profile.saved();
        assert!(saved.get("provider").is_none(), "{saved}");
        assert!(saved.get("models").is_none(), "{saved}");
    }
}

#[test]
fn a_listing_that_cannot_be_fetched_keeps_the_model_with_a_warning() {
    // Nothing listens on this port once the listener is dropped.
    let origin = {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let profile = Profile::new(declared_opencode_go(&origin));

    let selected = profile.run(
        &["provider", "opencode-go", "kimi-k3"],
        &[("PROXY_TOKEN", "proxy-only")],
    );

    assert!(selected.status.success(), "{}", text(&selected.stderr));
    assert!(text(&selected.stderr).contains("saved unchecked"));
    assert_eq!(profile.saved()["models"]["opencode-go"], "kimi-k3");
}

#[test]
fn starting_on_opencode_go_with_no_model_says_how_to_choose_one() {
    // Selected by hand in settings, with no model saved for it.
    let profile = Profile::new(json!({"provider": "opencode-go", "session_titles": false}));

    let refused = profile.run(
        &["ask", "--no-save", "--timeout", "8000", "hi"],
        &[("OPENCODE_API_KEY", KEY)],
    );

    assert!(!refused.status.success());
    let stderr = text(&refused.stderr);
    assert!(stderr.contains("no model is selected for opencode-go"), "{stderr}");
    assert!(
        stderr.contains("`trogonai-agent provider opencode-go <model>`"),
        "{stderr}"
    );
    assert!(!stderr.contains(KEY), "a key must never be printed");
}

#[test]
fn usage_reports_the_go_plans_limits_with_the_providers_key() {
    let (origin, worker, seen) = serve_opencode("get /v1/usage ");
    let mut settings = declared_opencode_go(&origin);
    settings["provider"] = json!("opencode-go");
    settings["models"] = json!({"opencode-go": "kimi-k3"});
    settings["providers"]["opencode-go"]["plan_usage"] = json!("opencode");
    let profile = Profile::new(settings);

    let output = profile.run(&["usage", "--json"], &[("PROXY_TOKEN", "proxy-only")]);
    worker.join().unwrap();

    assert!(output.status.success(), "{}", text(&output.stderr));
    let report: Value = serde_json::from_str(text(&output.stdout).trim())
        .unwrap_or_else(|error| panic!("{error}: {}", text(&output.stdout)));
    assert_eq!(report["source"], "local", "{report}");
    let limits = report["plan_limits"].as_array().unwrap_or_else(|| panic!("{report}"));
    let names: Vec<&str> = limits.iter().filter_map(|limit| limit["name"].as_str()).collect();
    assert_eq!(names, ["5h", "weekly", "monthly"]);
    assert_eq!(limits[1]["reached"], true);
    let heads = seen.lock().unwrap().clone();
    let asked = heads
        .iter()
        .find(|head| head.starts_with("get /v1/usage "))
        .unwrap_or_else(|| panic!("the limits were asked for: {heads:?}"));
    assert_eq!(header(asked, "authorization"), Some("bearer proxy-only"));
}

#[test]
fn usage_reports_what_the_provider_said_a_turn_charged() {
    let (origin, worker, _seen) = serve_opencode("post ");
    let mut settings = declared_opencode_go(&origin);
    settings["provider"] = json!("opencode-go");
    settings["models"] = json!({"opencode-go": "kimi-k3"});
    settings["context"] = json!(false);
    settings["session_titles"] = json!(false);
    let profile = Profile::new(settings);

    let asked = profile.run(
        &["ask", "--no-save", "--timeout", "8000", "Reply with the marker."],
        &[("PROXY_TOKEN", "proxy-only")],
    );
    worker.join().unwrap();
    assert!(asked.status.success(), "{}", text(&asked.stderr));

    let output = profile.run(&["usage", "--json"], &[("PROXY_TOKEN", "proxy-only")]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let report: Value = serde_json::from_str(text(&output.stdout).trim())
        .unwrap_or_else(|error| panic!("{error}: {}", text(&output.stdout)));
    assert_eq!(report["source"], "local", "{report}");
    let spend = report["totals"]["spend"]
        .as_f64()
        .unwrap_or_else(|| panic!("no spend in {report}"));
    assert!((spend - 0.00412).abs() < 1e-9, "{report}");
    assert_eq!(report["totals"]["request_count"], 1, "{report}");
}

#[test]
fn credits_never_send_the_opencode_key_to_the_gateway() {
    // A gateway stand-in that notes any connection and closes it at once, so
    // a lookup that does reach it fails fast rather than waiting.
    let gateway = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    gateway.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", gateway.local_addr().unwrap());
    let reached = Arc::new(Mutex::new(false));
    let noted = Arc::clone(&reached);
    let done = Arc::new(Mutex::new(false));
    let stop = Arc::clone(&done);
    let watcher = thread::spawn(move || {
        while !*stop.lock().unwrap() {
            if gateway.accept().is_ok() {
                *noted.lock().unwrap() = true;
            }
            thread::sleep(Duration::from_millis(5));
        }
    });
    let profile = Profile::new(json!({
        "provider": "opencode-go",
        "models": {"opencode-go": "kimi-k3"},
    }));

    let output = profile.run(
        &["credits"],
        &[
            ("OPENCODE_API_KEY", KEY),
            ("TROGONAI_AGENT_GATEWAY_BASE_URL", origin.as_str()),
        ],
    );
    *done.lock().unwrap() = true;
    watcher.join().unwrap();

    let said = format!("{}{}", text(&output.stdout), text(&output.stderr));
    assert!(
        said.contains("Credits are unavailable for the selected provider."),
        "{said}"
    );
    assert!(!said.contains(KEY), "a key must never be printed");
    assert!(
        !*reached.lock().unwrap(),
        "credits reached the gateway with a configured provider's key"
    );
}
