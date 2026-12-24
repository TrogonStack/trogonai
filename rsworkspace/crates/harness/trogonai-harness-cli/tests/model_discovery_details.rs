//! Catalog discovery and ACP controls must describe the same model choices.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/private_modes.rs"]
mod private_modes;

const WAIT: Duration = Duration::from_secs(10);

struct CatalogFixture {
    origin: String,
    turns: Arc<Mutex<Vec<Value>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl CatalogFixture {
    fn new() -> Self {
        Self::for_premium(false)
    }

    fn for_premium(premium: bool) -> Self {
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
                socket.set_write_timeout(Some(WAIT)).unwrap();
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") {
                    socket.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                    assert!(request.len() < 64 * 1024);
                }
                let is_turn = request.starts_with(b"POST ");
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
                let body = if is_turn {
                    let selected_model = headers.lines().any(|line| {
                        line.split_once(':').is_some_and(|(name, value)| {
                            name.eq_ignore_ascii_case("ai-language-model-id")
                                && matches!(value.trim(), "provider/fast-lane-model" | "openai/gpt-6-astra")
                        })
                    });
                    let request_body: Value = serde_json::from_slice(&payload).unwrap();
                    if selected_model && request_body["toolChoice"]["type"] != "none" {
                        captured.lock().unwrap().push(request_body);
                    }
                    concat!(
                        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"fixture answer\"}\n\n",
                        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
                        "data: [DONE]\n\n",
                    )
                    .to_owned()
                } else {
                    let mut catalog = json!({"data":[
                        {"id":"provider/fast-lane-model", "name":"  Fast lane  ", "type":"language", "owned_by":"provider",
                            "tags":["tool-use"], "pricing":{"fast":{"input":"0.01","output":"0.02"}},
                            "reasoning_options":[{"type":"effort","values":["low","future-tier"]}]},
                        {"id":"provider/plain", "name":"   ", "type":"language", "tags":["tool-use"],
                            "reasoning_options":"bad", "pricing":{"fast":false}},
                        {"id":"google/restricted", "name":42, "type":"language", "owned_by":"google",
                            "pricing":{"service_tiers":{"priority":{},"ultrafast":{"input":"1","output":"1"}}}}
                    ]});
                    if premium {
                        catalog["data"].as_array_mut().unwrap().push(json!({
                            "id":"openai/gpt-6-astra", "type":"language", "owned_by":"OpenAI", "tags":["tool-use"],
                            "pricing":{"fast":{},"service_tiers":{"ultrafast":{"input":"1","output":"1"}}}
                        }));
                    }
                    catalog.to_string()
                };
                let content_type = if is_turn {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        Self {
            origin,
            turns,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for CatalogFixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

struct Profile(std::path::PathBuf);

impl Profile {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "trogonai-model-details-{}-{stamp}-{sequence}",
            std::process::id()
        ));
        private_modes::create_private_dir_all(path.join(".trogonai-agent")).unwrap();
        let path = path.canonicalize().unwrap();
        private_modes::write_private(
            path.join(".trogonai-agent/settings.json"),
            json!({"models":{"gateway":"provider/fast-lane-model"},"session_titles":false,"context":false}).to_string(),
        )
        .unwrap();
        Self(path)
    }

    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
        )
    )]
    fn command(&self, fixture: &CatalogFixture) -> Command {
        let mut command = Command::new(agent_binary::path());
        command
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TROGONAI_AGENT_GATEWAY_BASE_URL", &fixture.origin)
            .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
            .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
            .env("TROGONAI_AGENT_BENCH", "1")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .current_dir(&self.0);
        command
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let result = std::fs::remove_dir_all(&self.0);
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

struct AcpClient {
    child: Child,
    input: Option<ChildStdin>,
    frames: mpsc::Receiver<Value>,
    reader: Option<thread::JoinHandle<()>>,
}

impl AcpClient {
    fn new(profile: &Profile, fixture: &CatalogFixture) -> Self {
        let mut child = profile
            .command(fixture)
            .arg("acp")
            .env("AI_GATEWAY_API_KEY", "fixture-token")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let output = child.stdout.take().unwrap();
        let (send, frames) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let frame = serde_json::from_str(&line.unwrap()).unwrap();
                if send.send(frame).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            frames,
            reader: Some(reader),
        }
    }

    fn request(&mut self, id: i64, method: &str, params: Value) -> Value {
        writeln!(
            self.input.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        loop {
            let frame = self.frames.recv_timeout(WAIT).unwrap();
            if frame["id"] == id {
                return frame;
            }
        }
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        self.input.take();
        self.child.wait().unwrap();
        self.reader.take().unwrap().join().unwrap();
    }
}

#[test]
fn public_fake_catalog_json_and_acp_choices_agree_without_inventing_support() {
    let fixture = CatalogFixture::new();
    let profile = Profile::new();
    let output = profile.command(&fixture).args(["models", "--json"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let listing: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(listing["count"], 3);
    assert_eq!(listing["shown_count"], 3);
    assert_eq!(listing["more_count"], 0);
    assert_eq!(listing["private_models_hidden"], true);
    let models = listing["models"].as_array().expect("model details");
    let fast = models
        .iter()
        .find(|entry| entry["id"] == "provider/fast-lane-model")
        .unwrap();
    assert_eq!(fast["name"], "Fast lane");
    assert_eq!(fast["efforts"], json!(["low", "future-tier"]));
    assert_eq!(fast["fast"], true);
    assert_eq!(fast["ultrafast"], false);
    for id in ["provider/plain", "google/restricted"] {
        let detail = models.iter().find(|entry| entry["id"] == id).unwrap();
        assert!(detail.get("name").is_none());
        assert_eq!(detail["efforts"], json!([]));
        assert_eq!(detail["fast"], false);
        assert_eq!(detail["ultrafast"], false);
    }
    let mut client = AcpClient::new(&profile, &fixture);
    assert!(
        client
            .request(1, "initialize", json!({"protocolVersion":1}))
            .get("error")
            .is_none()
    );
    let new = client.request(2, "session/new", json!({"mcpServers":[]}));
    let options = new["result"]["configOptions"].as_array().unwrap();
    assert_eq!(
        options
            .iter()
            .find(|entry| entry["id"] == "fast")
            .unwrap_or_else(|| panic!("Fast missing from new session: {new}"))["currentValue"],
        "false"
    );
    let effort = options.iter().find(|entry| entry["id"] == "effort").unwrap();
    let choices: Vec<_> = effort["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["value"].clone())
        .collect();
    assert_eq!(choices, vec![json!("auto"), json!("low"), json!("future-tier")]);
}

fn fast_value(response: &Value) -> Option<&str> {
    response["result"]["configOptions"]
        .as_array()?
        .iter()
        .find(|option| option["id"] == "fast")?["currentValue"]
        .as_str()
}

#[test]
fn native_fast_reaches_the_provider_and_explicit_off_survives_reopening() {
    let fixture = CatalogFixture::new();
    let profile = Profile::new();
    let session_id;
    {
        let mut client = AcpClient::new(&profile, &fixture);
        assert!(
            client
                .request(1, "initialize", json!({"protocolVersion":1}))
                .get("error")
                .is_none()
        );
        let new = client.request(2, "session/new", json!({"mcpServers":[]}));
        session_id = new["result"]["sessionId"].as_str().unwrap().to_owned();
        assert_eq!(fast_value(&new), Some("false"));
        let fast = client.request(
            3,
            "session/set_config_option",
            json!({"sessionId":session_id,"configId":"fast","value":"true"}),
        );
        assert_eq!(fast_value(&fast), Some("true"));
        let prompt = client.request(
            4,
            "session/prompt",
            json!({"sessionId":session_id,"prompt":[{"type":"text","text":"Reply briefly."}]}),
        );
        assert!(prompt.get("error").is_none(), "{prompt}");
        assert_eq!(fixture.turns.lock().unwrap().len(), 1);
        assert_eq!(
            fixture.turns.lock().unwrap()[0]["providerOptions"]["gateway"]["speed"],
            "fast"
        );
    }
    {
        let mut client = AcpClient::new(&profile, &fixture);
        assert!(
            client
                .request(1, "initialize", json!({"protocolVersion":1}))
                .get("error")
                .is_none()
        );
        let resumed = client.request(2, "session/resume", json!({"sessionId":session_id,"mcpServers":[]}));
        assert_eq!(fast_value(&resumed), Some("true"));
        let off = client.request(
            3,
            "session/set_config_option",
            json!({"sessionId":session_id,"configId":"fast","value":"false"}),
        );
        assert_eq!(fast_value(&off), Some("false"));
    }
    let mut client = AcpClient::new(&profile, &fixture);
    assert!(
        client
            .request(1, "initialize", json!({"protocolVersion":1}))
            .get("error")
            .is_none()
    );
    let loaded = client.request(2, "session/load", json!({"sessionId":session_id,"mcpServers":[]}));
    assert_eq!(fast_value(&loaded), Some("false"));
    let prompt = client.request(
        3,
        "session/prompt",
        json!({"sessionId":session_id,"prompt":[{"type":"text","text":"Reply briefly."}]}),
    );
    assert!(prompt.get("error").is_none(), "{prompt}");
    assert_eq!(fixture.turns.lock().unwrap().len(), 2);
    assert!(
        fixture.turns.lock().unwrap()[1]["providerOptions"]["gateway"]
            .get("speed")
            .is_none()
    );
}

#[test]
fn native_premium_is_host_admitted_delivered_and_explicit_off_survives_resume() {
    let fixture = CatalogFixture::for_premium(true);
    let profile = Profile::new();
    private_modes::write_private(
        profile.0.join(".trogonai-agent/settings.json"),
        json!({"models":{"gateway":"openai/gpt-6-astra"},"session_titles":false,"context":false}).to_string(),
    )
    .unwrap();
    let premium_value = |reply: &Value| -> Option<String> {
        reply["result"]["configOptions"]
            .as_array()?
            .iter()
            .find(|option| option["id"] == "ultrafast")?["currentValue"]
            .as_str()
            .map(str::to_owned)
    };
    let id;
    {
        let mut client = AcpClient::new(&profile, &fixture);
        assert!(
            client
                .request(1, "initialize", json!({"protocolVersion":1}))
                .get("error")
                .is_none()
        );
        let new = client.request(2, "session/new", json!({"cwd":profile.0,"mcpServers":[]}));
        id = new["result"]["sessionId"].as_str().unwrap().to_owned();
        assert_eq!(premium_value(&new).as_deref(), Some("false"));
        let on = client.request(
            3,
            "session/set_config_option",
            json!({"sessionId":id,"configId":"ultrafast","value":"true"}),
        );
        assert_eq!(premium_value(&on).as_deref(), Some("true"));
        let prompt = client.request(
            4,
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"Reply briefly."}]}),
        );
        assert!(prompt.get("error").is_none(), "{prompt}");
        let turns = fixture.turns.lock().unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0]["providerOptions"]["openai"]["serviceTier"], "ultrafast");
        assert!(turns[0]["providerOptions"]["gateway"].get("speed").is_none());
    }
    {
        let mut client = AcpClient::new(&profile, &fixture);
        assert!(
            client
                .request(1, "initialize", json!({"protocolVersion":1}))
                .get("error")
                .is_none()
        );
        let resumed = client.request(2, "session/resume", json!({"sessionId":id,"mcpServers":[]}));
        assert_eq!(premium_value(&resumed).as_deref(), Some("true"));
        let off = client.request(
            3,
            "session/set_config_option",
            json!({"sessionId":id,"configId":"ultrafast","value":"false"}),
        );
        assert_eq!(premium_value(&off).as_deref(), Some("false"));
    }
    let mut client = AcpClient::new(&profile, &fixture);
    assert!(
        client
            .request(1, "initialize", json!({"protocolVersion":1}))
            .get("error")
            .is_none()
    );
    let loaded = client.request(2, "session/load", json!({"sessionId":id,"mcpServers":[]}));
    assert_eq!(premium_value(&loaded).as_deref(), Some("false"));
    let prompt = client.request(
        3,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Reply briefly."}]}),
    );
    assert!(prompt.get("error").is_none(), "{prompt}");
    let turns = fixture.turns.lock().unwrap();
    assert_eq!(turns.len(), 2);
    assert!(turns[1]["providerOptions"].get("openai").is_none());
}
