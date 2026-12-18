//! Independent native processes must share rotating-grant refresh ownership.

#![cfg(any(target_os = "macos", target_os = "linux"))]
#![allow(clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use futures_executor::block_on;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{CancelToken, NoSecretStore};
use trogonai_harness_host_native::clock::{BlockingTimer, SystemClock};
use trogonai_harness_mcp::credential_store::{CredentialQuery, CredentialStore};
use trogonai_harness_types::Credential;

use terminal_acceptance_tests::private_modes;

#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

#[path = "support/fixture_server.rs"]
mod fixture_server;
use fixture_server::FixtureServer;

/// Hang guard, not a latency claim, for every wait in this file. Each wait already follows the
/// fixture's own signal (a wire frame, an open lock file, a process exit, a gate response) and
/// fails at once when a product exits first; this bound only ends a run in which the signal never
/// comes. It is sized for a machine loaded far past an idle one: these tests take about 1 s idle but
/// over 5 s at load 35 to 60 on 16 CPUs (#3201), the failure a fixed 5 s deadline produced.
const HANG_GUARD: Duration = Duration::from_secs(120);

struct Fixture {
    server: FixtureServer,
    wire: PathBuf,
}

impl Fixture {
    fn start(home: &Path, isolate_session_writes: bool) -> Self {
        let wire = home.join("refresh-wire.internal.trogonai.md");
        let mut command = Command::new("/usr/bin/python3");
        command
            .args(["-I", "-S"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mcp_refresh_server.py"))
            .arg(&wire)
            .arg(if isolate_session_writes {
                "isolate-session-writes"
            } else {
                "concurrent"
            })
            .env_clear();
        Self {
            server: FixtureServer::start(command),
            wire,
        }
    }

    fn base(&self) -> &str {
        &self.server.base
    }

    fn frames(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.wire)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn release(&self) {
        self.release_gate("/release");
    }

    fn release_initialize(&self) {
        self.release_gate("/release-initialize");
    }

    fn release_gate(&self, path: &str) {
        let authority = self.base().strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(authority).unwrap();
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.contains("200"));
    }
}

struct Product(Child);

impl Product {
    fn start(home: &Path, label: &str) -> Self {
        let workspace = home.join(label);
        std::fs::create_dir(&workspace).unwrap();
        Self(
            Command::new(env!("CARGO_BIN_EXE_trogonai-agent"))
                .args(["ask", "Use the wire echo tool."])
                .env_clear()
                .env("HOME", home)
                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                .env("SHELL", "/bin/bash")
                .env("TERM", "xterm-256color")
                .env("NO_PROXY", "127.0.0.1,localhost")
                .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
                .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
                .current_dir(workspace)
                .stdin(Stdio::null())
                .stdout(Stdio::from(
                    std::fs::File::create(home.join(format!("{label}-stdout.internal.trogonai.md"))).unwrap(),
                ))
                .stderr(Stdio::from(
                    std::fs::File::create(home.join(format!("{label}-stderr.internal.trogonai.md"))).unwrap(),
                ))
                .spawn()
                .unwrap(),
        )
    }

    fn finish(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + HANG_GUARD;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "native product did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Product {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn finish_with_isolated_session_writes(
    fixture: &Fixture,
    a: &mut Product,
    b: &mut Product,
) -> (std::process::ExitStatus, std::process::ExitStatus) {
    let deadline = Instant::now() + HANG_GUARD;
    let mut statuses = [None, None];
    let mut released = false;
    loop {
        for (status, product) in statuses.iter_mut().zip([&mut *a, &mut *b]) {
            if status.is_none() {
                *status = product.0.try_wait().unwrap();
            }
        }
        if !released
            && statuses.iter().any(Option::is_some)
            && fixture.frames().iter().any(|frame| frame["phase"] == "initialize_held")
        {
            // Initialize arrival order need not match process spawn order.
            fixture.release_initialize();
            released = true;
        }
        if let [Some(a_status), Some(b_status)] = statuses {
            assert!(released, "both products exited before the held initialize was released");
            return (a_status, b_status);
        }
        assert!(Instant::now() < deadline, "native products did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn assert_durable_turns(home: &Path) {
    for label in ["first", "second"] {
        let workspace = home.join(label).canonicalize().unwrap();
        let sessions = std::fs::read_dir(home.join(".trogonai-agent/sessions")).unwrap();
        let matching: Vec<_> = sessions
            .filter_map(|entry| {
                let directory = entry.unwrap().path();
                let bytes = std::fs::read(directory.join("session.json")).ok()?;
                let metadata: Value = serde_json::from_slice(&bytes).unwrap();
                let root = Path::new(metadata["workspace_root"].as_str().unwrap());
                (root.canonicalize().unwrap() == workspace).then_some(directory)
            })
            .collect();
        assert_eq!(matching.len(), 1, "one durable session for {label}");
        let directory = &matching[0];
        let state = terminal_acceptance_tests::saved_session_state(directory);
        let turns = state.history.turns();
        assert_eq!(turns.len(), 1, "one committed turn for {label}");
        assert!(
            turns[0]
                .assistant_text()
                .is_some_and(|text| text.contains("shared-refresh-ok"))
        );
    }
}

/// Waits for the fixture to show `condition`, failing at once if a product in `products` exits
/// first (then the condition can never come true) and after `HANG_GUARD` if nothing happens.
fn wait_until(what: &str, products: &mut [&mut Product], mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + HANG_GUARD;
    while !condition() {
        for product in products.iter_mut() {
            let exited = product.0.try_wait().unwrap();
            assert!(
                exited.is_none(),
                "a product exited ({exited:?}) before the fixture showed {what}"
            );
        }
        assert!(Instant::now() < deadline, "fixture never showed {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn configure(home: &Path, base: &str) {
    private_modes::write_private(
        home.join(".trogonai-agent/mcp.json"),
        json!({"mcp":{"wire":{
            "type":"http", "url":format!("{base}/mcp"), "required":true,
            "auth":{"client_id":"fixture-client"}
        }}})
        .to_string(),
    )
    .unwrap();
    let path = home.join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["permission"] =
        json!({"*":"deny", "capability_search":"allow", "mcp_select_tool":"allow", "mcp_wire_echo":"allow"});
    settings["providers"]["pty"]["model_metadata"] =
        json!({"pty/model":{"context_window":65536,"max_output_tokens":4096,"supports_tool_use":true}});
    std::fs::write(path, settings.to_string()).unwrap();
    let directory = home.join(".trogonai-agent/mcp-credentials");
    std::fs::create_dir(&directory).unwrap();
    #[cfg(unix)]
    {
        std::fs::set_permissions(home.join(".trogonai-agent"), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = directory.join("credentials.json");
    std::fs::write(
        &path,
        json!({"version":1,"credentials":[{
            "server_identity":"wire", "endpoint":format!("{base}/mcp"), "resource":format!("{base}/mcp"),
            "issuer":base, "client_id":"fixture-client", "client_secret":null,
            "access_token":"access-0", "refresh_token":"R0", "scope":"read", "token_type":"Bearer",
            "token_endpoint_auth_method":"none", "expires_at_ms":0,
            "authorization_endpoint":format!("{base}/authorize"), "token_endpoint":format!("{base}/token"),
            "revocation_endpoint":null
        }]})
        .to_string(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn contender_files(pid: u32) -> String {
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("/usr/bin/python3")
            .args(["-I", "-S"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mcp_refresh_open_files.py"))
            .arg(pid.to_string())
            .env_clear()
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "refresh-lock observation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_dir(format!("/proc/{pid}/fd"))
            .unwrap()
            .filter_map(|entry| {
                std::fs::read_link(entry.ok()?.path())
                    .ok()
                    .map(|path| path.to_string_lossy().into_owned())
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn native_refresh_scenario(mutation: Option<&str>) {
    let profile = terminal_acceptance_tests::Profile::new("shared-refresh", None, false);
    let fixture = Fixture::start(profile.home(), mutation.is_none());
    let path = profile.home().join(".trogonai-agent/settings.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["provider"] = json!("pty");
    settings["models"] = json!({"pty":"pty/model"});
    settings["providers"] = json!({"pty":{"protocol":"openai-chat-completions","base_url":format!("{}/v1",fixture.base()),"auth":{"type":"none"},"tool_choice_mode":"send"}});
    std::fs::write(path, settings.to_string()).unwrap();
    configure(profile.home(), fixture.base());
    let mut a = Product::start(profile.home(), "first");
    wait_until("the held token request", &mut [&mut a], || {
        fixture.frames().iter().any(|frame| frame["method"] == "token")
    });
    let mut b = Product::start(profile.home(), "second");
    let (a_pid, b_pid) = (a.0.id(), b.0.id());
    wait_until(
        "the second product waiting on the refresh lock",
        &mut [&mut a, &mut b],
        || {
            let opened = contender_files(b_pid);
            let waiting = opened
                .lines()
                .any(|line| line.contains("/refresh-") && line.ends_with(".lock"));
            if waiting {
                std::fs::write(
                    profile.home().join("contender-lock.internal.trogonai.md"),
                    format!("first_pid={a_pid} second_pid={b_pid}\n{opened}"),
                )
                .unwrap();
            }
            waiting
        },
    );
    let held = fixture.frames();
    assert_eq!(held.iter().filter(|frame| frame["method"] == "token").count(), 1);
    if let Some(mutation) = mutation {
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "native_store_mutation_worker", "--nocapture"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("TROGONAI_AGENT_REFRESH_MUTATION_HOME", profile.home())
            .env("TROGONAI_AGENT_REFRESH_MUTATION_MODE", mutation)
            .env(
                "TROGONAI_AGENT_REFRESH_MUTATION_ENDPOINT",
                format!("{}/mcp", fixture.base()),
            )
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "native mutation worker: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    fixture.release();
    let (a_status, b_status) = if mutation.is_none() {
        finish_with_isolated_session_writes(&fixture, &mut a, &mut b)
    } else {
        (a.finish(), b.finish())
    };
    let exit_receipt = json!({
        "first":{"status":a_status.to_string(),"code":a_status.code(),"success":a_status.success()},
        "second":{"status":b_status.to_string(),"code":b_status.code(),"success":b_status.success()},
    });
    std::fs::write(
        profile.home().join("product-exits.internal.trogonai.md"),
        exit_receipt.to_string(),
    )
    .unwrap();
    if mutation != Some("logout") {
        assert!(
            a_status.success(),
            "first product: {a_status}; second product: {b_status}"
        );
        assert!(
            b_status.success(),
            "first product: {a_status}; second product: {b_status}"
        );
        assert_durable_turns(profile.home());
    }
    let frames = fixture.frames();
    let grants: Vec<_> = frames.iter().filter(|frame| frame["method"] == "token").collect();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0]["grant"], "R0");
    assert_eq!(grants[0]["accepted"], true);
    let calls: Vec<_> = frames.iter().filter(|frame| frame["method"] == "tools/call").collect();
    if mutation == Some("logout") {
        assert!(calls.is_empty(), "logged-out processes must not call tools");
        assert!(
            !profile
                .home()
                .join(".trogonai-agent/mcp-credentials/credentials.json")
                .exists()
        );
        return;
    }
    assert_eq!(calls.len(), 2);
    let expected_access = if mutation.is_some() { "new-login" } else { "access-1" };
    let expected_refresh = if mutation.is_some() { "new-grant" } else { "R1" };
    assert!(
        calls
            .iter()
            .all(|frame| frame["authorization"] == format!("Bearer {expected_access}"))
    );
    let durable: Value = serde_json::from_slice(
        &std::fs::read(profile.home().join(".trogonai-agent/mcp-credentials/credentials.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(durable["credentials"][0]["access_token"], expected_access);
    assert_eq!(durable["credentials"][0]["refresh_token"], expected_refresh);
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn native_store_mutation_worker() {
    let Some(home) = std::env::var_os("TROGONAI_AGENT_REFRESH_MUTATION_HOME") else {
        return;
    };
    let endpoint = std::env::var("TROGONAI_AGENT_REFRESH_MUTATION_ENDPOINT").unwrap();
    let mode = std::env::var("TROGONAI_AGENT_REFRESH_MUTATION_MODE").unwrap();
    let store = CredentialStore::new(
        PrivateStore::new(trogonai_harness_host_native::private_state::open_private_dir(Path::new(&home)).unwrap()),
        Arc::new(NoSecretStore),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
    );
    let cancel = CancelToken::new();
    if mode == "logout" {
        assert_eq!(block_on(store.delete("wire", &endpoint, &cancel)).unwrap().removed, 1);
    } else {
        assert_eq!(mode, "new-login");
        let mut credentials = block_on(store.load(
            CredentialQuery {
                server_identity: "wire",
                endpoint: &endpoint,
                resource: None,
                issuer: None,
            },
            &cancel,
        ))
        .unwrap()
        .unwrap();
        credentials.access_token = Credential::new("new-login").unwrap();
        credentials.refresh_token = Some(Credential::new("new-grant").unwrap());
        credentials.expires_at_ms = i64::MAX;
        block_on(store.save("wire", &credentials, &cancel)).unwrap();
    }
}

#[test]
fn independent_native_products_share_one_rotating_refresh_and_call_tools() {
    native_refresh_scenario(None);
}

#[test]
fn native_logout_during_held_refresh_stays_removed_and_prevents_tool_calls() {
    native_refresh_scenario(Some("logout"));
}

#[test]
fn native_new_login_during_held_refresh_wins_and_can_call_tools() {
    native_refresh_scenario(Some("new-login"));
}
