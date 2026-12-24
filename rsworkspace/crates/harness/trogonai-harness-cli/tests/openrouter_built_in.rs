//! The built-in `openrouter` provider, driven through the real binary: selectable and keyed with nothing declared, and
//! replaced entirely by a declaration of the same id.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/private_modes.rs"]
mod private_modes;

const WAIT: Duration = Duration::from_secs(10);
const KEY: &str = "sk-or-loopback-only";
const MARKER: &str = "TROGONAI_OPENROUTER_ROUTE_OK";

struct Profile(PathBuf);

impl Profile {
    fn new(settings: Value) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "trogonai-openrouter-{}-{stamp}-{}",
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
fn the_built_in_openrouter_provider_is_selectable_with_nothing_declared() {
    let profile = Profile::new(json!({}));

    let selected = profile.run(&["provider", "openrouter"], &[]);
    assert!(selected.status.success(), "{}", text(&selected.stderr));
    assert!(text(&selected.stdout).contains("Provider set to openrouter."));
    let saved = profile.saved();
    assert_eq!(saved["provider"], "openrouter");
    assert_eq!(saved["models"]["openrouter"], "openrouter/free");
    assert!(
        saved.get("providers").is_none(),
        "a built-in provider is never written to settings: {saved}"
    );

    // An OpenAI-compatible provider lists what it declares, so this asks
    // nobody: the sandbox has no route to openrouter.ai.
    let models = profile.run(&["models"], &[]);
    assert!(models.status.success(), "{}", text(&models.stderr));
    assert!(text(&models.stdout).contains("openrouter/free"));
}

#[test]
fn the_built_in_openrouter_provider_reads_its_key_from_the_environment() {
    let profile = Profile::new(json!({"provider": "openrouter"}));

    let without = text(&profile.run(&["doctor"], &[]).stdout);
    assert!(without.contains("auth=missing"), "{without}");
    assert!(without.contains("OPENROUTER_API_KEY"), "{without}");

    let with = text(&profile.run(&["doctor"], &[("OPENROUTER_API_KEY", KEY)]).stdout);
    assert!(with.contains("auth=configured provider"), "{with}");
    assert!(with.contains("model=openrouter/free"), "{with}");
    assert!(!with.contains(KEY), "a key must never be printed");
}

/// A loopback chat completions endpoint that answers once and keeps the
/// request head it was sent.
fn serve_one_answer() -> (String, thread::JoinHandle<()>, Arc<Mutex<Option<String>>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(None));
    let captured = Arc::clone(&seen);
    let worker = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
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

#[test]
fn declaring_the_openrouter_id_points_the_built_in_somewhere_else() {
    let (origin, worker, seen) = serve_one_answer();
    let profile = Profile::new(json!({
        "provider": "openrouter",
        "models": {"openrouter": "openrouter/free"},
        "context": false,
        "session_titles": false,
        "providers": {"openrouter": {
            "protocol": "openai-chat-completions",
            "base_url": format!("{origin}/v1"),
            "auth": {"type": "bearer", "env": "PROXY_TOKEN"},
        }},
    }));

    let output = profile.run(
        &[
            "ask",
            "--json",
            "--no-save",
            "--timeout",
            "8000",
            "Reply with the marker.",
        ],
        &[("PROXY_TOKEN", "proxy-only"), ("OPENROUTER_API_KEY", KEY)],
    );
    worker.join().unwrap();

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains(MARKER), "{}", text(&output.stdout));
    let head = seen
        .lock()
        .unwrap()
        .clone()
        .expect("the turn reached the declared endpoint");
    assert!(head.starts_with("post /v1/chat/completions "), "{head}");
    assert!(head.contains("authorization: bearer proxy-only\r\n"), "{head}");
    assert!(
        !head.contains(KEY),
        "the declaration replaces the built-in, key and all"
    );
}
