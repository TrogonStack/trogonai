//! Real macOS socket policy at the acceptance driver's subprocess boundary.

#![cfg(target_os = "macos")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::{Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use terminal_acceptance_tests::{FixtureUnixSocket, configure_fixture_socket_policy};

const PROBE_PATH: &str = "TROGONAI_FIXTURE_SOCKET_PROBE_PATH";
const POLICY_MODE: &str = "TROGONAI_FIXTURE_SOCKET_POLICY_MODE";
const PROBE_RECORD: &str = "TROGONAI_FIXTURE_SOCKET_PROBE=";
const POLICY_RECORD: &str = "TROGONAI_FIXTURE_SOCKET_POLICY=";
const LINE: &[u8] = b"fixture-owned-socket-probe\n";
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    root: PathBuf,
    allowed: FixtureUnixSocket,
    unrelated: FixtureUnixSocket,
}

impl Fixture {
    fn new() -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let ordinal = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "hf{}-{:x}-{}",
            std::process::id(),
            stamp & 0xffff_ffff,
            ordinal,
        ));
        std::fs::create_dir(&root).expect("a fresh fixture directory");
        let root = root.canonicalize().unwrap();
        let allowed = FixtureUnixSocket::bind(&root.join("h\"\\.sock")).expect("the fixture owns its quoted socket");
        let unrelated =
            FixtureUnixSocket::bind(&root.join("u.sock")).expect("an unrelated endpoint is already listening");
        Self {
            root,
            allowed,
            unrelated,
        }
    }

    fn policy(&self, explicit: bool) -> String {
        let mut command = helper("fixture_policy_child", &self.root);
        command.env(POLICY_MODE, if explicit { "explicit" } else { "ordinary" });
        command.env("HERDR_SOCKET_PATH", self.unrelated.path());
        command.env("HERDR_PANE_ID", "w1:p1");
        command.env(
            terminal_acceptance_tests::FIXTURE_SOCKET_POLICY_ENV,
            "(version 1) (allow default)",
        );
        configure_fixture_socket_policy(&mut command, &self.root, explicit.then_some(&self.allowed))
            .expect("only an owned endpoint can configure the fixture policy");
        let value = record(&run(command), POLICY_RECORD);
        assert_eq!(value["transport_present"], explicit);
        value["policy"]
            .as_str()
            .expect("the actual generated policy")
            .to_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

fn helper(test: &str, home: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args([test, "--exact", "--nocapture"]);
    command.env_clear();
    command.env("HOME", home);
    command.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    command.env("SHELL", "/bin/bash");
    command.env("TERM", "dumb");
    command.env("NO_PROXY", "127.0.0.1,localhost");
    command.env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1");
    command.env("TROGONAI_AGENT_AUTO_UPGRADE", "0");
    command
}

fn run(mut command: Command) -> Output {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("the owned policy helper starts");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if child.try_wait().expect("the owned helper is waitable").is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the owned socket policy helper exceeded five seconds");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.stdout.len() < 64 * 1024 && output.stderr.len() < 64 * 1024);
    output
}

fn record(output: &Output, prefix: &str) -> Value {
    let text = std::str::from_utf8(&output.stdout).unwrap();
    let records = text
        .lines()
        .filter_map(|line| line.split_once(prefix).map(|(_, value)| value))
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 1, "the helper must report one actual outcome: {text}");
    serde_json::from_str(records[0]).expect("the controlled helper emits JSON")
}

fn probe(policy: &str, path: &Path, home: &Path) -> Value {
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command.args(["-p", policy]);
    command.arg(std::env::current_exe().unwrap());
    command.args(["fixture_socket_probe_child", "--exact", "--nocapture"]);
    command.env_clear();
    command.env("HOME", home);
    command.env(PROBE_PATH, path);
    record(&run(command), PROBE_RECORD)
}

fn denied(value: &Value) {
    assert_eq!(value["connected"], false, "{value}");
    assert_eq!(value["kind"], "PermissionDenied", "{value}");
    assert_eq!(value["raw_os_error"], rustix::io::Errno::PERM.raw_os_error(), "{value}");
}

fn no_connection(socket: &FixtureUnixSocket) {
    let listener = socket.try_clone_listener().unwrap();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

#[test]
fn an_explicit_owned_fixture_endpoint_is_reachable_under_the_actual_policy() {
    let fixture = Fixture::new();
    let policy = fixture.policy(true);
    let outcome = probe(&policy, fixture.allowed.path(), &fixture.root);
    assert_eq!(
        outcome["connected"], true,
        "FIXTURE_OWNED_SOCKET_MUST_BE_GRANTED: {outcome}"
    );
    let listener = fixture.allowed.try_clone_listener().unwrap();
    listener.set_nonblocking(true).unwrap();
    let (mut stream, _) = listener.accept().expect("the real fixture listener accepted the probe");
    stream.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut line = Vec::new();
    let mut buffer = [0_u8; 64];
    loop {
        assert!(
            Instant::now() < deadline,
            "the accepted fixture socket must reach EOF within one second"
        );
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => line.extend_from_slice(&buffer[..count]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!("the accepted fixture socket could not be read: {error}"),
        }
    }
    assert_eq!(line, LINE);
    no_connection(&fixture.unrelated);
}

#[test]
fn an_explicit_fixture_grant_never_admits_the_unrelated_existing_unix_socket() {
    let fixture = Fixture::new();
    let policy = fixture.policy(true);
    denied(&probe(&policy, fixture.unrelated.path(), &fixture.root));
    no_connection(&fixture.unrelated);
    no_connection(&fixture.allowed);
}

#[test]
fn ordinary_driver_discards_ambient_herdr_and_dedicated_policy_variables() {
    let fixture = Fixture::new();
    let policy = fixture.policy(false);
    assert_eq!(policy, terminal_acceptance_tests::sandbox_policy(&fixture.root));
    denied(&probe(&policy, fixture.unrelated.path(), &fixture.root));
    denied(&probe(&policy, fixture.allowed.path(), &fixture.root));
    no_connection(&fixture.unrelated);
    no_connection(&fixture.allowed);
}

#[test]
fn ordinary_command_ignores_a_dedicated_policy_even_when_the_variable_is_present() {
    let fixture = Fixture::new();
    let mut command = helper("fixture_policy_child", &fixture.root);
    command.env(POLICY_MODE, "ordinary");
    command.env("HERDR_SOCKET_PATH", fixture.unrelated.path());
    command.env("HERDR_PANE_ID", "w1:p1");
    command.env(
        terminal_acceptance_tests::FIXTURE_SOCKET_POLICY_ENV,
        "(version 1) (allow default)",
    );
    let value = record(&run(command), POLICY_RECORD);
    assert_eq!(value["transport_present"], true);
    let policy = value["policy"].as_str().unwrap();
    assert_eq!(policy, terminal_acceptance_tests::sandbox_policy(&fixture.root));
    denied(&probe(policy, fixture.unrelated.path(), &fixture.root));
    denied(&probe(policy, fixture.allowed.path(), &fixture.root));
    no_connection(&fixture.unrelated);
    no_connection(&fixture.allowed);
}

#[test]
fn replacing_the_owned_endpoint_refuses_policy_generation() {
    let fixture = Fixture::new();
    std::fs::remove_file(fixture.allowed.path()).unwrap();
    let _replacement = std::os::unix::net::UnixListener::bind(fixture.allowed.path()).unwrap();
    let error = terminal_acceptance_tests::sandbox_policy_with_fixture_socket(&fixture.root, &fixture.allowed)
        .expect_err("a replacement listener has no owned grant");
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn fixture_socket_probe_child() {
    let Some(path) = std::env::var_os(PROBE_PATH) else {
        return;
    };
    let value = match UnixStream::connect(PathBuf::from(path)) {
        Ok(mut stream) => {
            stream.set_write_timeout(Some(Duration::from_secs(1))).unwrap();
            stream.write_all(LINE).unwrap();
            json!({"connected": true})
        }
        Err(error) => json!({
            "connected": false,
            "kind": format!("{:?}", error.kind()),
            "raw_os_error": error.raw_os_error(),
        }),
    };
    println!("{PROBE_RECORD}{value}");
}

#[test]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn fixture_policy_child() {
    let Ok(mode) = std::env::var(POLICY_MODE) else {
        return;
    };
    let supplied = std::env::var(terminal_acceptance_tests::FIXTURE_SOCKET_POLICY_ENV).ok();
    let command = match mode.as_str() {
        "explicit" => {
            terminal_acceptance_tests::isolated_command_with_fixture_policy(r#"["tui"]"#, supplied.as_deref())
        }
        "ordinary" => terminal_acceptance_tests::isolated_command(r#"["tui"]"#),
        _ => panic!("unknown controlled policy mode"),
    };
    assert_eq!(command.args[0], "-p");
    println!(
        "{POLICY_RECORD}{}",
        json!({
            "transport_present": supplied.is_some(),
            "policy": command.args[1],
        })
    );
}
