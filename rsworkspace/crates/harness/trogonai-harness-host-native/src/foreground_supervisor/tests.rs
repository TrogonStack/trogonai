use futures_executor::block_on;

#[cfg(target_os = "linux")]
use trogon_std::env::{ReadEnv as _, SystemEnv};

use super::*;

#[test]
fn detach_puts_this_process_in_a_session_of_its_own() {
    // A process that is already a session leader (as a test binary's own
    // process sometimes is not, but a `setsid` call always answers either
    // way) reports the same outcome either way `detach` is asked twice in
    // a run, so this only checks that the safe call itself succeeds or
    // fails in the one documented way.
    let supervisor = NativeForegroundSupervisor::new();
    match supervisor.detach() {
        Ok(()) | Err(SupervisorError::Refused(_)) => {}
        Err(other) => panic!("detach reported an unexpected error: {other:?}"),
    }
}

#[test]
fn watch_termination_reports_a_flag_that_is_not_yet_raised() {
    let supervisor = NativeForegroundSupervisor::new();
    let watch = supervisor
        .watch_termination()
        .expect("registering a SIGTERM flag does not need privileges");
    assert!(!watch.requested());
}

#[test]
fn a_target_that_exits_is_reported_as_ended_with_its_own_code() {
    let supervisor = NativeForegroundSupervisor::new();
    let mut target =
        block_on(supervisor.start_target(Command::new("sh").arg("-c").arg("exit 7"), TargetStart::Running))
            .expect("sh is available on every host this test runs on");

    let status = loop {
        if let Some(status) = block_on(target.ended()) {
            break status;
        }
    };
    assert_eq!(status, ExitStatus::Code(7));
}

#[test]
fn a_suspended_target_is_not_reported_as_ended_until_continued() {
    let supervisor = NativeForegroundSupervisor::new();
    // `TargetStart::Suspended` is a post-spawn `SIGSTOP`. A child whose
    // whole body is `exit 0` can finish in that window (Linux CI) and look
    // like a successful reap. `sleep` is still alive if the stop is late.
    let mut target = block_on(supervisor.start_target(Command::new("sleep").arg("30"), TargetStart::Suspended))
        .expect("sleep is available on every host this test runs on");

    assert_eq!(
        block_on(target.ended()),
        None,
        "a target stopped at birth must not be reported as ended"
    );
    let pid = target.pid().expect("a started target has a pid");
    rustix::process::kill_process(raw_pid(pid).expect("a positive pid"), Signal::CONT)
        .expect("continuing a stopped process does not need privileges");
    assert_eq!(
        block_on(target.ended()),
        None,
        "a continued sleep must still be running"
    );
    block_on(target.kill());
    let status = block_on(target.reap());
    assert!(
        matches!(status, Some(ExitStatus::Signal(_))),
        "a killed target ends by signal, not by its own code: {status:?}"
    );
}

#[test]
fn kill_ends_a_target_that_would_otherwise_keep_running() {
    let supervisor = NativeForegroundSupervisor::new();
    let mut target = block_on(supervisor.start_target(Command::new("sleep").arg("30"), TargetStart::Running))
        .expect("sleep is available on every host this test runs on");

    block_on(target.kill());
    let status = block_on(target.reap());
    assert!(
        matches!(status, Some(ExitStatus::Signal(_))),
        "a killed target ends by signal, not by its own code: {status:?}"
    );
}

#[test]
fn kill_after_reap_does_not_signal_a_recycled_process_id() {
    struct OwnedChild(std::process::Child);

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[expect(
        clippy::zombie_processes,
        reason = "NativeSupervisedTarget owns waitpid reaping, which this regression asserts before modelling PID reuse"
    )]
    let child = std::process::Command::new("true").spawn().expect("true is available");
    let mut target = NativeSupervisedTarget {
        pid: process_id(&child).expect("the target has a process id"),
        status: None,
    };
    assert_eq!(block_on(target.reap()), Some(ExitStatus::Code(0)));
    let mut unrelated = OwnedChild(
        std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep is available"),
    );
    // Model PID recycling after a real reap without forcing kernel wraparound.
    target.pid = process_id(&unrelated.0).expect("the unrelated child has a process id");
    block_on(target.kill());
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
    while std::time::Instant::now() < deadline {
        assert!(
            unrelated.0.try_wait().expect("the child is observable").is_none(),
            "kill after reap signalled a different process using the stale target PID"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn reap_returns_the_same_status_ended_already_cached() {
    let supervisor = NativeForegroundSupervisor::new();
    let mut target =
        block_on(supervisor.start_target(Command::new("sh").arg("-c").arg("exit 3"), TargetStart::Running))
            .expect("sh is available on every host this test runs on");

    let ended = loop {
        if let Some(status) = block_on(target.ended()) {
            break status;
        }
    };
    assert_eq!(block_on(target.reap()), Some(ended));
}

#[cfg(not(target_os = "linux"))]
#[test]
fn bind_lifetime_to_parent_is_a_no_op_off_linux() {
    NativeForegroundSupervisor::new()
        .bind_lifetime_to_parent()
        .expect("off Linux there is nothing to ask the kernel");
}

/// Kills the stand-in for trogonai and asserts the supervisor it spawned is gone.
///
/// The re-exec writes its progress to files because the test harness
/// captures stdout. `PR_SET_PDEATHSIG` does not exist off Linux.
#[cfg(target_os = "linux")]
#[test]
fn killing_the_parent_kills_the_supervisor() {
    const TEST_NAME: &str = "foreground_supervisor::tests::killing_the_parent_kills_the_supervisor";
    const ROLE: &str = "TROGONAI_AGENT_HOST_NATIVE_PARENT_DEATH_ROLE";
    const DIR: &str = "TROGONAI_AGENT_HOST_NATIVE_PARENT_DEATH_DIR";
    let role = SystemEnv.var(ROLE).ok();
    let directory = SystemEnv.var(DIR).ok();
    match role.as_deref() {
        Some("supervisor") => {
            let directory = directory.expect("the parent passed a directory");
            NativeForegroundSupervisor::new()
                .bind_lifetime_to_parent()
                .expect("arming the parent-death signal");
            std::fs::write(std::path::Path::new(&directory).join("armed"), b"1").expect("the armed marker");
            std::thread::sleep(std::time::Duration::from_secs(60));
            std::process::exit(2);
        }
        Some("parent") => {
            let directory = directory.expect("the test passed a directory");
            let executable = std::env::current_exe().expect("this test binary");
            let supervisor = std::process::Command::new(executable)
                .arg(TEST_NAME)
                .arg("--exact")
                .env(ROLE, "supervisor")
                .env(DIR, &directory)
                .spawn()
                .expect("the supervisor");
            let armed = std::path::Path::new(&directory).join("armed");
            assert!(wait_for(&armed), "the supervisor did not arm the parent-death signal");
            std::fs::write(
                std::path::Path::new(&directory).join("pid"),
                supervisor.id().to_string(),
            )
            .expect("the pid file");
            std::thread::sleep(std::time::Duration::from_secs(60));
            std::process::exit(3);
        }
        Some(_) => {}
        // Adopting orphans is a setting of the whole process. In the process
        // the other tests share, it would also hand this process every orphan
        // they leave, as zombies nobody reaps.
        None => {
            let status = std::process::Command::new(std::env::current_exe().expect("this test binary"))
                .arg(TEST_NAME)
                .arg("--exact")
                .env(ROLE, "reaper")
                .status()
                .expect("the reaper");
            assert!(status.success(), "the reaper failed: {status}");
            return;
        }
    }

    let directory = std::env::temp_dir().join(format!("trogonai-parent-death-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a scratch directory");
    // Adopt the supervisor when its parent dies, so this process can reap it
    // and see the signal.
    rustix::process::set_child_subreaper(Some(rustix::process::getpid())).expect("this process can adopt orphans");
    let executable = std::env::current_exe().expect("this test binary");
    let mut parent = std::process::Command::new(executable)
        .arg(TEST_NAME)
        .arg("--exact")
        .env(ROLE, "parent")
        .env(DIR, &directory)
        .spawn()
        .expect("the parent");
    let pid_path = directory.join("pid");
    assert!(wait_for(&pid_path), "the parent did not report the supervisor");
    let recorded = std::fs::read_to_string(&pid_path).expect("the pid file");
    let supervisor_id: u32 = recorded.trim().parse().expect("a pid");
    let parent_pid =
        raw_pid(ProcessId::new(i32::try_from(parent.id()).expect("a parent pid")).expect("a positive pid"))
            .expect("a parent pid");
    rustix::process::kill_process(parent_pid, Signal::KILL).expect("killing the parent");
    let _ = parent.wait();

    let supervisor_pid =
        raw_pid(ProcessId::new(i32::try_from(supervisor_id).expect("a supervisor pid")).expect("a positive pid"))
            .expect("a supervisor pid");
    let started = std::time::Instant::now();
    let status = loop {
        match waitpid(Some(supervisor_pid), WaitOptions::NOHANG) {
            Ok(Some((_, status))) => break status,
            Ok(None) | Err(Errno::INTR) | Err(Errno::CHILD)
                if started.elapsed() < std::time::Duration::from_secs(5) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            other => {
                panic!("the supervisor was still alive after its parent was killed: {other:?}")
            }
        }
    };
    assert_eq!(
        status.terminating_signal(),
        Some(Signal::KILL.as_raw()),
        "the kernel should have killed the supervisor with its parent"
    );
    let _ = std::fs::remove_dir_all(&directory);
}

#[cfg(target_os = "linux")]
fn wait_for(path: &std::path::Path) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(10) {
        if path.exists() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}
