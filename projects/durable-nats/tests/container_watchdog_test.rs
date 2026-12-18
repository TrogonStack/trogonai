//! A test process that ends without dropping its fixtures must not leave its NATS container running: each
//! running container holds a kernel key, and a box whose keys run out cannot start any container. That covers a
//! run that is interrupted or times out (SIGTERM, which the testcontainers watchdog handles) and a process that
//! is killed with SIGKILL or aborts, which only the process lifeline behind `start_tied` covers.
//!
//!   cargo test --test container_watchdog_test -- --ignored

#![cfg(unix)]

use std::process::Command;
use std::time::{Duration, Instant};

use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};

use trogon_nats::test_support::StartTied;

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

    let deadline = Instant::now() + Duration::from_secs(30);
    while exists(id) {
        if Instant::now() >= deadline {
            docker(&["rm", "--force", id]);
            panic!("the container {id} outlived its test process ({how})");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Starts a server, then ends its own process the way the parent asked, so no drop runs.
#[tokio::test]
#[ignore]
async fn terminated_child() {
    let Some(how) = std::env::var_os(CHILD) else {
        return;
    };
    let container = GenericImage::new("nats", "2.14.6")
        .with_exposed_port(4222.tcp())
        .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
        .with_cmd(["-js"])
        .start_tied()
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
