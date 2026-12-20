//! A test process that ends without dropping its fixtures must not leave its NATS container running: each
//! running container holds a kernel key, and a box whose keys run out cannot start any container. The process
//! lifeline behind `start_tied` covers a run that is interrupted or times out (SIGTERM), a process killed with
//! SIGKILL, and one that aborts. The `dev` command removes its own container the same way.
//!
//!   cargo test --test container_watchdog_test -- --ignored

#![cfg(unix)]

use std::io::{BufRead, BufReader, Lines};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};

use trogon_nats::test_support::start_tied;

/// Set in the child process to how it ends: `TERM`, `KILL` or `abort`.
const CHILD: &str = "DURABLE_NATS_TERMINATED_CHILD";
const ID_PREFIX: &str = "terminated-child-container=";

#[test]
#[ignore]
fn container_goes_when_its_test_process_is_terminated() {
    container_goes_when_its_test_process_ends("TERM");
}

#[test]
#[ignore]
fn container_goes_when_its_test_process_is_killed() {
    container_goes_when_its_test_process_ends("KILL");
}

#[test]
#[ignore]
fn container_goes_when_its_test_process_aborts() {
    container_goes_when_its_test_process_ends("abort");
}

fn container_goes_when_its_test_process_ends(how: &str) {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "terminated_child", "--ignored", "--nocapture"])
        .env(CHILD, how)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let id = stderr
        .lines()
        .find_map(|line| line.strip_prefix(ID_PREFIX))
        .unwrap_or_else(|| panic!("the child never started its server: {stderr}"));

    assert_goes(id, how);
}

fn assert_goes(id: &str, how: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while exists(id) {
        if Instant::now() >= deadline {
            docker(&["rm", "--force", id]);
            panic!("the container {id} outlived its process ({how})");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
#[ignore]
fn dev_container_goes_when_the_command_is_killed() {
    dev_container_goes_when_the_command_gets("KILL");
}

#[test]
#[ignore]
fn dev_container_goes_when_its_terminal_closes() {
    dev_container_goes_when_the_command_gets("HUP");
}

fn dev_container_goes_when_the_command_gets(signal: &str) {
    let mut dev = start_dev();
    let id = dev.container_id();

    Command::new("kill")
        .args([&format!("-{signal}"), &dev.process.id().to_string()])
        .status()
        .unwrap();
    assert!(!dev.process.wait().unwrap().success());
    assert_goes(&id, signal);
}

#[test]
#[ignore]
fn dev_and_its_container_go_when_the_test_panics() {
    let mut started = None;
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let dev = start_dev();
        started = Some((dev.process.id().to_string(), dev.container_id()));
        panic!("forced");
    }));
    assert!(panicked.is_err());
    let (pid, id) = started.expect("dev did not start");

    let signal = |signal: &str| {
        Command::new("kill")
            .args([signal, &pid])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    let running = signal("-0");
    if running {
        signal("-KILL");
    }
    assert_goes(&id, "panic");
    assert!(
        !running,
        "dev (pid {pid}) outlived the test that started it"
    );
}

/// A running `dev`. Dropping it, also when a test panics, ends the process and removes its container.
struct Dev {
    process: Child,
    /// The rest of its output, which it still writes to.
    stdout: Lines<BufReader<ChildStdout>>,
    /// Unknown until `dev` prints it. Its own helper removes the container of one that ended before that.
    container_name: Option<String>,
}

impl Dev {
    fn spawn() -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_durable-nats"))
            .arg("dev")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(process.stdout.take().unwrap()).lines();
        Self {
            process,
            stdout,
            container_name: None,
        }
    }

    fn container_id(&self) -> String {
        let name = self.container_name.as_deref().unwrap();
        let id = docker(&["ps", "--quiet", "--filter", &format!("name={name}")]);
        assert!(!id.is_empty(), "the container {name} is not running");
        id
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        // A second panic here would abort the test process, so failures are ignored.
        let _ = self.process.kill();
        let _ = self.process.wait();
        if let Some(name) = &self.container_name {
            let _ = Command::new("docker")
                .args(["rm", "--force", "--volumes", name])
                .output();
        }
    }
}

/// Starts `dev` and waits for its container. Started again when the engine picked a host port that was taken, as
/// `start_tied` does: a rootless engine does not see the ports in use outside its own network namespace.
fn start_dev() -> Dev {
    const ATTEMPTS: usize = 10;
    let mut stderr = String::new();
    for _ in 0..ATTEMPTS {
        let mut dev = Dev::spawn();
        dev.container_name = dev
            .stdout
            .by_ref()
            .map_while(Result::ok)
            .find_map(|line| line.strip_prefix("NATS container: ").map(str::to_owned));
        if dev.container_name.is_some() {
            return dev;
        }
        stderr = std::io::read_to_string(dev.process.stderr.take().unwrap()).unwrap();
        let port_taken = ["address already in use", "port is already allocated"]
            .iter()
            .any(|collision| stderr.contains(collision));
        if !port_taken {
            break;
        }
    }
    panic!("dev ended before it started its server: {stderr}");
}

/// Starts a server, then ends its own process the way the parent asked, so no drop runs.
#[tokio::test]
#[ignore]
async fn terminated_child() {
    let Some(how) = std::env::var_os(CHILD) else {
        return;
    };
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await
    .unwrap();
    eprintln!("{ID_PREFIX}{}", container.id());
    match how.to_str() {
        Some("abort") => std::process::abort(),
        Some(signal @ ("TERM" | "KILL")) => {
            Command::new("kill")
                .args([&format!("-{signal}"), &std::process::id().to_string()])
                .status()
                .unwrap();
        }
        _ => panic!("{CHILD} must be TERM, KILL or abort"),
    }
    std::thread::sleep(Duration::from_secs(60));
}

fn exists(id: &str) -> bool {
    !docker(&["ps", "--all", "--quiet", "--filter", &format!("id={id}")]).is_empty()
}

fn docker(args: &[&str]) -> String {
    let output = Command::new("docker").args(args).output().unwrap();
    assert!(
        output.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}
