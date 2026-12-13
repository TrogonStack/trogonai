//! Native attached-process cleanup must remain cooperative on a single executor.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

use std::cell::Cell;
use std::sync::mpsc;
use std::time::Duration;
use trogon_std::env::{ReadEnv as _, SystemEnv};

use futures_executor::block_on;
use futures_util::{StreamExt, future};
use trogonai_harness_host::{Attached, Command, ProcessAttach};
use trogonai_harness_host_native::NativeProcessAttach;

fn ready_server() -> (Attached, i32) {
    let mut attached = block_on(
        NativeProcessAttach.attach(
            Command::new("sh")
                .arg("-c")
                .arg("trap '' TERM; printf '%s\\n' $$; while :; do sleep 1; done"),
        ),
    )
    .expect("the server starts");
    let ready = block_on(attached.output.next())
        .expect("the server announces readiness")
        .expect("readiness is readable");
    let pid = std::str::from_utf8(&ready)
        .expect("the pid is text")
        .trim()
        .parse()
        .expect("the server reports its pid after installing its TERM handler");
    (attached, pid)
}

fn watchdog(pid: i32) -> (mpsc::Sender<bool>, std::thread::JoinHandle<bool>) {
    let (release, released) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let requested = released.recv_timeout(Duration::from_secs(5));
        if requested.as_ref().copied().unwrap_or(true)
            && let Some(pid) = rustix::process::Pid::from_raw(pid)
        {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        requested.is_ok()
    });
    (release, worker)
}

#[test]
fn terminating_a_term_ignoring_server_yields_to_other_executor_work() {
    let (mut attached, pid) = ready_server();
    let (release, watchdog) = watchdog(pid);
    let finished = Cell::new(false);
    let observed_pending = block_on(async {
        let cleanup = async {
            attached.process.terminate().await;
            finished.set(true);
        };
        let independent = async { !finished.get() };
        future::join(cleanup, independent).await.1
    });
    release.send(false).expect("the watchdog is still waiting");
    assert!(block_on(attached.process.reap()).is_some());
    assert!(watchdog.join().expect("the watchdog completes"));
    assert!(observed_pending, "termination monopolized the executor");
}

#[test]
fn reaping_a_running_server_yields_to_work_that_releases_it() {
    let (mut attached, pid) = ready_server();
    let (release, watchdog) = watchdog(pid);
    let finished = Cell::new(false);
    let (exit, observed_pending) = block_on(async {
        let cleanup = async {
            let exit = attached.process.reap().await;
            finished.set(true);
            exit
        };
        let independent = async {
            let pending = !finished.get();
            let _ = release.send(true);
            pending
        };
        future::join(cleanup, independent).await
    });
    let released_by_executor = watchdog.join().expect("the watchdog completes");
    assert!(exit.is_some());
    assert_eq!(attached.process.diagnostics().exit, exit);
    assert!(observed_pending, "reaping monopolized the executor");
    assert!(released_by_executor, "only the external watchdog made progress");
}

#[test]
fn dropping_a_pending_reap_still_kills_and_reaps_the_server() {
    dropped_cleanup(false);
}

#[test]
fn dropping_a_pending_termination_still_kills_and_reaps_the_server() {
    dropped_cleanup(true);
}

fn dropped_cleanup(terminating: bool) {
    let (mut attached, pid) = ready_server();
    let (release, watchdog) = watchdog(pid);
    let mut reap = Box::pin(async {
        if terminating {
            attached.process.terminate().await;
        } else {
            let _ = attached.process.reap().await;
        }
    });
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    let pending = reap.as_mut().poll(&mut context).is_pending();
    drop(reap);
    drop(attached);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let server = rustix::process::Pid::from_raw(pid).expect("the pid is positive");
    while rustix::process::test_kill_process(server).is_ok() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let reaped = rustix::process::test_kill_process(server).is_err();
    let _ = release.send(!reaped);
    let released_by_executor = watchdog.join().expect("the watchdog completes");
    assert!(pending, "the reap future blocked its first poll");
    assert!(reaped, "dropping the handle left an unreaped server");
    assert!(released_by_executor, "drop cleanup required the watchdog");
}

#[test]
fn cancelling_reap_does_not_hold_termination_behind_a_blocking_wait() {
    let (mut attached, pid) = ready_server();
    let (release, watchdog) = watchdog(pid);
    let mut reap = attached.process.reap();
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    let pending = reap.as_mut().poll(&mut context).is_pending();
    drop(reap);
    block_on(attached.process.terminate());
    let exit = block_on(attached.process.reap());
    let repeated_exit = block_on(attached.process.reap());
    let _ = release.send(false);
    let released_by_executor = watchdog.join().expect("the watchdog completes");
    assert!(pending, "the reap future blocked its first poll");
    assert!(exit.is_some());
    assert_eq!(exit, repeated_exit);
    assert!(released_by_executor, "only the watchdog unblocked termination");
}

#[test]
fn a_reaped_leaders_descendants_still_receive_termination() {
    let mut attached = block_on(NativeProcessAttach.attach(
        Command::new("sh").arg("-c").arg(
            "sh -c 'trap \"printf terminated; exit 0\" TERM; printf \"ready\\n\"; while :; do sleep 1; done' & printf 'leader:%s\\n' $$; exit 0",
        ),
    )).unwrap();
    let mut output = String::new();
    while !output.contains("ready\n") || !output.contains("leader:") {
        let chunk = block_on(attached.output.next()).unwrap().unwrap();
        output.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    let pid = output
        .lines()
        .find_map(|line| line.strip_prefix("leader:"))
        .unwrap()
        .parse()
        .unwrap();
    let (release, watchdog) = watchdog(pid);
    assert!(block_on(attached.process.reap()).is_some());
    block_on(attached.process.terminate());
    while let Some(chunk) = block_on(attached.output.next()) {
        output.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
    }
    let _ = release.send(false);
    let _ = watchdog.join().unwrap();
    assert!(
        output.contains("terminated"),
        "descendant did not receive TERM: {output:?}"
    );
}

const EXITED_HOST_FIXTURE: &str = "TROGONAI_AGENT_TEST_EXITED_ATTACHED_HOST";

#[test]
fn host_retaining_an_exited_attached_leader() {
    let Some(root) = SystemEnv.var_os(EXITED_HOST_FIXTURE) else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    let mut attached = block_on(
        NativeProcessAttach.attach(
            Command::new("sh")
                .arg("-c")
                .arg("sh \"$1/descendant.sh\" \"$1\" & printf 'leader:%s\\n' $$; exit 0")
                .arg("trogonai-exited-leader")
                .arg(root.to_str().unwrap()),
        ),
    )
    .unwrap();
    let mut output = String::new();
    while !output.contains("leader:") {
        let chunk = block_on(attached.output.next()).unwrap().unwrap();
        output.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    let ready_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !root.join("descendant").exists() && std::time::Instant::now() < ready_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    if SystemEnv
        .var("TROGONAI_AGENT_TEST_TERMINATE_EXITED_ATTACHED_HOST")
        .as_deref()
        == Ok("1")
    {
        block_on(attached.process.terminate());
    } else {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while attached.process.diagnostics().exit.is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    std::fs::write(root.join("host-ready"), output).unwrap();
    std::mem::forget(attached);
    std::thread::park();
}

#[test]
fn a_descendant_does_not_outlive_a_killed_host_after_its_leader_exits() {
    check_killed_host_after_leader_exit(false);
}

#[test]
fn a_terminated_leaders_descendant_keeps_host_crash_cleanup_until_reap() {
    check_killed_host_after_leader_exit(true);
}

fn check_killed_host_after_leader_exit(terminate: bool) {
    let root = std::env::temp_dir().join(format!(
        "trogonai-exited-group-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("descendant.sh"),
        "trap '' TERM\nprintf '%s\\n' $$ > \"$1/descendant\"\nwhile :; do sleep 1; done\n",
    )
    .unwrap();
    let mut host = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "host_retaining_an_exited_attached_leader", "--nocapture"])
        .env(EXITED_HOST_FIXTURE, &root)
        .env(
            "TROGONAI_AGENT_TEST_TERMINATE_EXITED_ATTACHED_HOST",
            if terminate { "1" } else { "" },
        )
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ready_deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !(root.join("host-ready").exists() && root.join("descendant").exists())
        && std::time::Instant::now() < ready_deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    let ready = root.join("host-ready").exists() && root.join("descendant").exists();
    host.kill().unwrap();
    host.wait().unwrap();
    let descendant = std::fs::read_to_string(root.join("descendant"))
        .ok()
        .and_then(|pid| pid.trim().parse().ok())
        .and_then(rustix::process::Pid::from_raw);
    let alive = || descendant.is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok());
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while ready && alive() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let terminated = !alive();
    if !terminated && let Some(pid) = descendant {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
    }
    std::fs::remove_dir_all(root).unwrap();
    assert!(ready, "the host and descendant never became ready");
    assert!(
        terminated,
        "the descendant outlived host crash cleanup after the leader exited"
    );
}
