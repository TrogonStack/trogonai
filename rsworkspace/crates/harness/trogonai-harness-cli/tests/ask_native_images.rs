//! `trogonai-agent ask --image` must hand the picture to a vision model, not a text stand-in.
#![allow(clippy::panic, clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/private_modes.rs"]
mod private_modes;

const WAIT: Duration = Duration::from_secs(10);
const PNG_BASE64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

struct Fixture {
    origin: String,
    catalog: &'static str,
    turns: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Fixture {
    fn new(catalog: &'static str, turn_path: &'static str, turn_body: &'static str) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let turns = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&turns);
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
                let headers = String::from_utf8(request).unwrap();
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                let mut payload = vec![0; length];
                socket.read_exact(&mut payload).unwrap();
                let is_turn = headers.starts_with("POST ") && headers.contains(turn_path);
                let (content_type, body) = if is_turn {
                    captured.lock().unwrap().push(String::from_utf8(payload).unwrap());
                    ("text/event-stream", turn_body)
                } else {
                    ("application/json", catalog)
                };
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        Self {
            origin,
            catalog,
            turns,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
        let _ = self.catalog;
    }
}

struct Profile(PathBuf);

impl Profile {
    fn new(settings: Value) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "trogonai-ask-images-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        private_modes::create_private_dir_all(path.join(".trogonai-agent")).unwrap();
        let path = path.canonicalize().unwrap();
        private_modes::write_private(path.join(".trogonai-agent/settings.json"), settings.to_string()).unwrap();
        std::fs::create_dir_all(path.join("my shots")).unwrap();
        let png = decode_base64(PNG_BASE64);
        std::fs::write(path.join("my shots/shot.png"), png).unwrap();
        Self(path)
    }

    fn ask(&self, configure: impl FnOnce(&mut Command)) -> std::process::Output {
        let mut command = self.command();
        command
            .args(["ask", "--json", "--timeout", "8000", "--image"])
            .arg(self.0.join("my shots/shot.png"))
            .arg("Describe the picture.");
        configure(&mut command);
        command.output().unwrap()
    }

    fn resume_last(&self, prompt: &str) -> std::process::Output {
        let mut command = self.command();
        command
            .args(["ask", "--json", "--timeout", "8000", "--resume", "last"])
            .arg(prompt);
        command.output().unwrap()
    }

    fn saved_session_dirs(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.0.join(".trogonai-agent/sessions"))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.join("events.jsonl").is_file())
            .collect()
    }

    fn rewrite_saved_sessions_as_an_older_trogonai_wrote_them(&self) -> usize {
        let sessions = self.0.join(".trogonai-agent/sessions");
        let mut rewritten = 0;
        for session in std::fs::read_dir(&sessions).unwrap().flatten() {
            let events = session.path().join("events.jsonl");
            if !events.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(&events).unwrap();
            let mut aged_text = String::new();
            let mut ends = Vec::new();
            for line in text.lines() {
                let mut frame: Value = serde_json::from_str(line).unwrap();
                rewritten += age_images(&mut frame);
                aged_text.push_str(&frame.to_string());
                aged_text.push('\n');
                ends.push(aged_text.len());
            }
            std::fs::write(&events, &aged_text).unwrap();
            for entry in std::fs::read_dir(session.path()).unwrap().flatten() {
                let path = entry.path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                let is_commit = name.starts_with("commit.") && name.ends_with(".json");
                if name == "checkpoint.json" {
                    std::fs::remove_file(&path).unwrap();
                    continue;
                }
                if !is_commit {
                    continue;
                }
                let mut record: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
                age_images(&mut record);
                let through = record["through_seq"].as_u64().unwrap() as usize;
                record["through_event_log_bytes"] = json!(ends[through - 1]);
                std::fs::write(&path, record.to_string()).unwrap();
            }
        }
        rewritten
    }

    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
        )
    )]
    fn command(&self) -> Command {
        let mut command = Command::new(agent_binary::path());
        command
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("SHELL", "/bin/sh")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .env("TROGONAI_AGENT_BENCH", "1")
            .current_dir(&self.0)
            .stdin(Stdio::null());
        command
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn age_images(value: &mut Value) -> usize {
    match value {
        Value::Object(fields) => {
            let mut aged = 0;
            if let Some(Value::Array(images)) = fields.get_mut("images") {
                for image in images {
                    let Some(image) = image.as_object_mut() else {
                        continue;
                    };
                    image.remove("snapshot_path");
                    image.remove("snapshot_sha256");
                    image.remove("id");
                    aged += 1;
                }
            }
            aged + fields.values_mut().map(age_images).sum::<usize>()
        }
        Value::Array(items) => items.iter_mut().map(age_images).sum(),
        _ => 0,
    }
}

fn decode_base64(text: &str) -> Vec<u8> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        _ => 63,
    };
    let mut out = Vec::new();
    let mut bits = 0u32;
    let mut count = 0;
    for c in text.bytes().filter(|c| *c != b'=') {
        bits = (bits << 6) | u32::from(value(c));
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    out
}

fn assert_native_image_with_saved_copy_note(output: &std::process::Output, turn: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "ask failed: {stderr}");
    assert!(
        turn.contains(PNG_BASE64),
        "the image bytes were not sent natively: {turn}"
    );
    assert!(
        turn.contains("[Image #1 (image/png) is saved at "),
        "the saved copy note is missing: {turn}"
    );
}

#[test]
fn a_configured_vision_provider_receives_the_image_natively() {
    let fixture = Fixture::new(
        "{}",
        "/chat/completions",
        concat!(
            "data: {\"id\":\"w\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"seen\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"w\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        ),
    );
    let profile = Profile::new(json!({
        "provider":"wire", "models":{"wire":"wire/model"}, "session_titles":false, "context":false,
        "providers":{"wire":{
            "protocol":"openai-chat-completions",
            "base_url":format!("{}/v1", fixture.origin),
            "auth":{"type":"none"},
            "tool_choice_mode":"send",
            "model_metadata":{"wire/model":{"supports_vision":true,"supports_tool_use":true}}
        }}
    }));
    let output = profile.ask(|_| {});
    let turns = fixture.turns.lock().unwrap();
    let turn = turns.last().unwrap_or_else(|| {
        panic!(
            "no turn reached the provider: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert!(turn.contains("image_url"), "{turn}");
    assert_native_image_with_saved_copy_note(&output, turn);
}

#[test]
fn an_ai_gateway_vision_model_receives_the_image_natively() {
    let fixture = Fixture::new(
        r#"{"data":[{"id":"provider/seer","name":"Seer","type":"language","owned_by":"provider","tags":["tool-use","vision"]}]}"#,
        "/",
        concat!(
            "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"seen\"}\n\n",
            "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
            "data: [DONE]\n\n",
        ),
    );
    let profile = Profile::new(json!({
        "models":{"gateway":"provider/seer"}, "session_titles":false, "context":false
    }));
    let output = profile.ask(|command| {
        command
            .env("TROGONAI_AGENT_GATEWAY_BASE_URL", &fixture.origin)
            .env("AI_GATEWAY_API_KEY", "fixture-token");
    });
    let turns = fixture.turns.lock().unwrap();
    let turn = turns
        .iter()
        .find(|turn| turn.contains("Describe the picture."))
        .unwrap_or_else(|| {
            panic!(
                "no turn reached the gateway: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
    assert!(turn.contains("\"mediaType\":\"image/png\""), "{turn}");
    assert_native_image_with_saved_copy_note(&output, turn);
}

#[test]
fn a_resumed_session_keeps_the_saved_copy_note_for_the_image_it_attached() {
    let fixture = Fixture::new(
        "{}",
        "/chat/completions",
        concat!(
            "data: {\"id\":\"w\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"seen\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"w\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        ),
    );
    let profile = Profile::new(json!({
        "provider":"wire", "models":{"wire":"wire/model"}, "session_titles":false, "context":false,
        "providers":{"wire":{
            "protocol":"openai-chat-completions",
            "base_url":format!("{}/v1", fixture.origin),
            "auth":{"type":"none"},
            "tool_choice_mode":"send",
            "model_metadata":{"wire/model":{"supports_vision":true,"supports_tool_use":true}}
        }}
    }));
    let first = profile.ask(|_| {});
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    let second = profile.resume_last("And what colour is it?");
    assert!(
        second.status.success(),
        "{}{}",
        String::from_utf8_lossy(&second.stderr),
        String::from_utf8_lossy(&second.stdout)
    );
    let turns = fixture.turns.lock().unwrap();
    let resumed = turns
        .iter()
        .find(|turn| turn.contains("And what colour is it?"))
        .unwrap_or_else(|| panic!("the resumed turn never reached the provider: {turns:?}"));
    assert!(
        resumed.contains(PNG_BASE64),
        "the resumed request did not send the image again: {resumed}"
    );
    assert!(
        resumed.contains("[Image #1 (image/png) is saved at "),
        "the resumed request lost the saved copy note: {resumed}"
    );
    drop(turns);
    let sessions = profile.saved_session_dirs();
    assert_eq!(sessions.len(), 1);
    let log = std::fs::read_to_string(sessions[0].join("events.jsonl")).unwrap();
    assert!(
        log.contains("\"snapshot_sha256\":\""),
        "the saved log lost the image digest: {log}"
    );
    assert!(!log.contains(PNG_BASE64), "the saved log holds the image bytes: {log}");
    let turns = fixture.turns.lock().unwrap();
    let resumed = turns
        .iter()
        .find(|turn| turn.contains("And what colour is it?"))
        .unwrap();
    assert!(
        !resumed.contains("my shots"),
        "the original attach path leaked into the resumed request: {resumed}"
    );
}

#[test]
fn a_session_saved_before_images_kept_an_identity_still_resumes_with_its_image() {
    let fixture = Fixture::new(
        "{}",
        "/chat/completions",
        concat!(
            "data: {\"id\":\"w\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"seen\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"w\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        ),
    );
    let profile = Profile::new(json!({
        "provider":"wire", "models":{"wire":"wire/model"}, "session_titles":false, "context":false,
        "providers":{"wire":{
            "protocol":"openai-chat-completions",
            "base_url":format!("{}/v1", fixture.origin),
            "auth":{"type":"none"},
            "tool_choice_mode":"send",
            "model_metadata":{"wire/model":{"supports_vision":true,"supports_tool_use":true}}
        }}
    }));
    let first = profile.ask(|_| {});
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    let adopted = profile.resume_last("Is it small?");
    assert!(adopted.status.success(), "{}", String::from_utf8_lossy(&adopted.stderr));
    assert!(profile.rewrite_saved_sessions_as_an_older_trogonai_wrote_them() > 0);
    let second = profile.resume_last("And what colour is it?");
    assert!(
        second.status.success(),
        "{}{}",
        String::from_utf8_lossy(&second.stderr),
        String::from_utf8_lossy(&second.stdout)
    );
    let turns = fixture.turns.lock().unwrap();
    let resumed = turns
        .iter()
        .find(|turn| turn.contains("And what colour is it?"))
        .unwrap_or_else(|| panic!("the resumed turn never reached the provider: {turns:?}"));
    assert!(
        resumed.contains("[Image #1 (image/png) is saved at "),
        "the resumed request lost the saved copy note: {resumed}"
    );
}

fn saved_image_copies(profile: &Profile) -> Vec<PathBuf> {
    let sessions = profile.saved_session_dirs();
    assert_eq!(sessions.len(), 1);
    std::fs::read_dir(sessions[0].join("images"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .collect()
}

fn resumable_vision_profile() -> (Fixture, Profile) {
    let fixture = Fixture::new(
        "{}",
        "/chat/completions",
        concat!(
            "data: {\"id\":\"w\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"seen\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"w\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        ),
    );
    let profile = Profile::new(json!({
        "provider":"wire", "models":{"wire":"wire/model"}, "session_titles":false, "context":false,
        "providers":{"wire":{
            "protocol":"openai-chat-completions",
            "base_url":format!("{}/v1", fixture.origin),
            "auth":{"type":"none"},
            "tool_choice_mode":"send",
            "model_metadata":{"wire/model":{"supports_vision":true,"supports_tool_use":true}}
        }}
    }));
    let first = profile.ask(|_| {});
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    (fixture, profile)
}

#[test]
fn a_resumed_session_leaves_out_an_image_whose_saved_copy_no_longer_matches() {
    let (fixture, profile) = resumable_vision_profile();
    let copies = saved_image_copies(&profile);
    assert_eq!(copies.len(), 1);
    let mut tampered = std::fs::read(&copies[0]).unwrap();
    tampered.push(0);
    std::fs::write(&copies[0], tampered).unwrap();

    let second = profile.resume_last("And what colour is it?");

    assert!(
        second.status.success(),
        "{}{}",
        String::from_utf8_lossy(&second.stderr),
        String::from_utf8_lossy(&second.stdout)
    );
    let turns = fixture.turns.lock().unwrap();
    let resumed = turns
        .iter()
        .find(|turn| turn.contains("And what colour is it?"))
        .unwrap_or_else(|| panic!("the resumed turn never reached the provider: {turns:?}"));
    assert!(
        !resumed.contains(PNG_BASE64),
        "an image that failed its digest was sent: {resumed}"
    );
}

#[test]
fn a_resumed_session_whose_saved_copy_is_gone_is_damaged() {
    let (fixture, profile) = resumable_vision_profile();
    for copy in saved_image_copies(&profile) {
        std::fs::remove_file(copy).unwrap();
    }

    let second = profile.resume_last("And what colour is it?");

    assert!(
        !second.status.success(),
        "a session missing a named image copy resumed anyway"
    );
    let turns = fixture.turns.lock().unwrap();
    assert!(
        turns.iter().all(|turn| !turn.contains("And what colour is it?")),
        "the damaged session still reached the provider"
    );
}
