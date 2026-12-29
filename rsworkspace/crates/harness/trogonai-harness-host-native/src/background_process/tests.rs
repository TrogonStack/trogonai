use trogonai_harness_types::process_token::TokenMatch;

#[cfg(target_os = "macos")]
use trogon_std::env::{ReadEnv as _, SystemEnv};

use super::*;
use crate::scratch::TempTree;
#[cfg(target_os = "macos")]
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::sync::Arc;

fn prepared(tree: &TempTree) -> Box<dyn PreparedProcess> {
    NativeBackgroundProcesses::new(Tracer::disabled())
        .spawn_prepared(SpawnRequest {
            cwd: tree.root(),
            log: &tree.path("out.log"),
            isolation: Isolation::None,
        })
        .expect("a shell can be started on a machine running these tests")
}

fn log(tree: &TempTree) -> String {
    std::fs::read_to_string(tree.path("out.log")).expect("the log was opened at spawn")
}

#[test]
fn a_prepared_command_runs_nothing_until_it_is_released() {
    let tree = TempTree::new("background-release");
    let mut process = prepared(&tree);
    assert!(!process.pid().is_empty());
    assert_eq!(log(&tree), "");

    process
        .release("printf 'ran\\n'")
        .expect("the wrapper is waiting on its release")
        .wait();

    let written = log(&tree);
    assert!(written.contains("ran"), "{written}");
    assert!(written.contains("__TROGONAI_EXIT_CODE__=0"), "{written}");
}

#[test]
fn a_prepared_command_that_is_never_released_runs_nothing_at_all() {
    let tree = TempTree::new("background-abandon");
    let mut process = prepared(&tree);

    let cleanup = process.close_and_wait(None, Duration::from_millis(2000));

    assert_eq!(cleanup, Cleanup::Confirmed);
    assert_eq!(log(&tree), "");
}

#[test]
fn a_released_command_reports_the_status_it_ended_with() {
    let tree = TempTree::new("background-status");
    let mut process = prepared(&tree);

    process
        .release("(exit 7)")
        .expect("the wrapper is waiting on its release")
        .wait();

    assert!(log(&tree).contains("__TROGONAI_EXIT_CODE__=7"), "{}", log(&tree));
}

#[test]
fn a_running_process_is_named_by_the_token_taken_from_it() {
    let processes = NativeBackgroundProcesses::new(Tracer::disabled());
    let mine = std::process::id().to_string();

    let token = processes
        .capture_token(&mine)
        .expect("this test is itself a running process");

    assert_eq!(processes.match_token(&mine, &token), TokenMatch::Matched);
}

#[cfg(target_os = "macos")]
#[test]
fn process_identity_works_without_sbin_on_the_search_path() {
    let output = Command::new(std::env::current_exe().expect("test executable"))
        .args([
            "--exact",
            "background_process::tests::a_running_process_is_named_by_the_token_taken_from_it",
        ])
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("run the identity check with a minimal search path");
    let results = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && results.contains("1 passed"), "{results}");
}

#[test]
fn text_that_is_not_a_process_id_is_refused_before_anything_is_asked() {
    let processes = NativeBackgroundProcesses::new(Tracer::disabled());

    assert_eq!(
        processes.capture_token("not-a-pid"),
        Err(BackgroundProcessError::InvalidPid)
    );
}

#[test]
fn descendants_come_back_deepest_first() {
    let pairs = [(10, 1), (11, 10), (12, 11), (13, 10), (14, 99)].map(|(pid, parent)| PidPair { pid, parent });
    let mut descendants = Vec::new();

    append_descendants(&pairs, 10, &mut descendants);

    assert_eq!(descendants, vec![12, 11, 13]);
}

#[test]
fn a_boot_identifier_reads_the_same_whichever_way_it_was_spelled() {
    assert_eq!(
        normalized_hex("AAAAAAAA-BBBB-4CCC-8DDD-EEEEEEEEEEEE\n").as_deref(),
        Some("aaaaaaaabbbb4ccc8dddeeeeeeeeeeee")
    );
    assert_eq!(
        normalized_hex(" aaaaaaaabbbb4ccc8dddeeeeeeeeeeee ").as_deref(),
        Some("aaaaaaaabbbb4ccc8dddeeeeeeeeeeee")
    );
}

#[test]
fn text_that_is_not_a_boot_identifier_is_refused() {
    assert!(normalized_hex("").is_none());
    assert!(normalized_hex("65e74932").is_none());
    assert!(normalized_hex("aaaaaaaabbbb4ccc8dddeeeeeeeeeeeea").is_none());
    assert!(normalized_hex("65e74932ccbf49fc92d1f014bf3fcebz").is_none());
}

#[test]
fn the_wrapper_refuses_to_run_anything_before_it_is_released() {
    assert!(WRAPPER.contains("IFS= read -r release || exit 125"));
    assert!(WRAPPER.contains("[ \"$release\" = \"$expected\" ] || exit 125"));
    assert!(WRAPPER.starts_with("printf 'R' >&2\n"));
    assert!(WRAPPER.contains("__TROGONAI_EXIT_CODE__=%s"));
}

#[test]
fn a_process_id_nothing_could_be_running_under_is_not_running() {
    assert!(!is_pid_running(0));
    assert!(!is_pid_running(-1));
}

/// The name of the program running as `pid` right now.
#[cfg(target_os = "linux")]
fn program_of(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()
}

/// The name of the program running as `pid` right now.
#[cfg(not(target_os = "linux"))]
fn program_of(pid: u32) -> Option<String> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "comm=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A parent that never reaps: `sh` backgrounds a `sleep`, records it, then
/// becomes a `sleep` itself, which never waits for its child.
///
/// Returns only once the parent has become that `sleep`. Until then it is
/// still a shell, and a shell reaps a background job that dies, so a child
/// killed in that gap would vanish instead of waiting as a zombie.
fn never_reaping_parent(tree: &TempTree) -> (std::process::Child, i32) {
    let record = tree.path("child.pid");
    let parent = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!(
            "sleep 30 & echo $! > {record}.tmp && mv {record}.tmp {record}; exec sleep 30",
            record = record.to_string_lossy()
        ))
        .process_group(0)
        .spawn()
        .expect("sh is available on this host");
    let deadline = Instant::now() + Duration::from_secs(5);
    let child = loop {
        if let Ok(pid) = std::fs::read_to_string(&record) {
            break pid.trim().parse().expect("a process id was recorded");
        }
        assert!(Instant::now() < deadline, "the child never started");
        std::thread::sleep(Duration::from_millis(5));
    };
    while !program_of(parent.id()).is_some_and(|program| program.trim().ends_with("sleep")) {
        assert!(Instant::now() < deadline, "the parent never became a sleep");
        std::thread::sleep(Duration::from_millis(5));
    }
    (parent, child)
}

fn wait_until_zombie(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !crate::process_lineage::has_exited(
        trogonai_harness_host::process_lineage::ProcessId::new(pid).expect("a positive pid"),
    ) {
        assert!(Instant::now() < deadline, "the process never exited");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_zombie_awaiting_its_parent_is_not_running() {
    let tree = TempTree::new("background-zombie");
    let (mut parent, child) = never_reaping_parent(&tree);
    assert!(is_pid_running(child), "the child is running");

    let native = process_id(child).expect("a positive pid");
    kill_process(native, RawSignal::KILL).expect("the child can be killed");
    wait_until_zombie(child);

    // Its parent never reaps it, so `kill(pid, 0)` still finds it.
    assert!(test_kill_process(native).is_ok(), "the child is a zombie");
    assert!(!is_pid_running(child));

    let _ = parent.kill();
    let _ = parent.wait();
}

#[test]
fn waiting_on_a_tree_ends_once_every_member_has_exited_even_unreaped() {
    let tree = TempTree::new("background-wait-zombies");
    let (mut parent, child) = never_reaping_parent(&tree);
    // This test reaps the root only at the end, and the child's parent never
    // reaps it, so both stay zombies once they are signalled.
    let mut root = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("sleep is available on this host");
    let root_pid = i32::try_from(root.id()).expect("a positive pid");

    // The grace never runs out, so only seeing the tree exit ends the wait.
    // The first pause ends the tree, so a second one means it was not seen.
    let mut pauses = 0;
    wait_for_process_tree_exit(root_pid, &[child], Duration::MAX, |_| {
        pauses += 1;
        assert_eq!(pauses, 1, "the wait went on after every member had exited");
        for pid in [root_pid, child] {
            kill_process(process_id(pid).expect("a positive pid"), RawSignal::TERM).expect("it can be signalled");
            wait_until_zombie(pid);
        }
    });

    assert_eq!(pauses, 1, "a running tree is waited on");
    let _ = root.wait();
    let _ = parent.kill();
    let _ = parent.wait();
}

#[test]
fn stopping_a_tree_whose_members_already_exited_does_not_force_kill_it() {
    let tree = TempTree::new("background-stop-zombies");
    let (mut parent, child) = never_reaping_parent(&tree);
    let trace = tree.path("trace.log");
    let sink = crate::FileTraceSink::create(&trace).expect("the log is creatable");
    let processes =
        NativeBackgroundProcesses::new(Tracer::new(Arc::new(crate::SystemClock::new())).with_sink(Arc::new(sink)));
    let root = child.to_string();
    let token = processes.capture_token(&root).expect("the root has a checked identity");
    kill_process(process_id(child).expect("a positive pid"), RawSignal::TERM).expect("the root can be signalled");
    wait_until_zombie(child);

    processes
        .signal_process(&root, &token)
        .expect("the tree can be signalled");

    let written = std::fs::read_to_string(&trace).expect("the log exists");
    assert!(!written.contains("force-killed"), "{written}");
    let _ = parent.kill();
    let _ = parent.wait();
}

#[test]
fn a_tree_member_that_ignores_term_is_still_killed_after_the_grace() {
    // An ignored signal stays ignored across `exec`, so the `sleep` that
    // replaces the shell never sees TERM. The marker is written once the
    // trap is in place, so TERM cannot arrive before it.
    let tree = TempTree::new("background-stubborn");
    let ready = tree.path("ready");
    let mut stubborn = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("trap '' TERM; : > {}; exec sleep 30", ready.to_string_lossy()))
        .process_group(0)
        .spawn()
        .expect("sh is available on this host");
    let root = stubborn.id().to_string();
    let processes = NativeBackgroundProcesses::new(Tracer::disabled());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "the trap was never set");
        std::thread::sleep(Duration::from_millis(5));
    }
    let token = processes.capture_token(&root).expect("the root has a checked identity");

    let started = Instant::now();
    processes
        .signal_process(&root, &token)
        .expect("the tree can be signalled");
    let elapsed = started.elapsed();

    let status = stubborn.wait().expect("the root was reaped");
    assert_eq!(
        status.signal(),
        Some(RawSignal::KILL.as_raw()),
        "a live member past the grace must be killed, not left: {status:?}"
    );
    assert!(
        elapsed >= TERMINATION_GRACE,
        "a live member was killed before the grace ran out: {elapsed:?}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn forced_cleanup_does_not_signal_a_process_whose_identity_changed_after_term() {
    const CHILD_MODE: &str = "TROGONAI_AGENT_BACKGROUND_IDENTITY_REGRESSION_CHILD";
    const TEST_NAME: &str =
        "background_process::tests::forced_cleanup_does_not_signal_a_process_whose_identity_changed_after_term";

    if SystemEnv.var_os(CHILD_MODE).is_some() {
        struct Target(Child);
        impl Drop for Target {
            fn drop(&mut self) {
                if matches!(self.0.try_wait(), Ok(None)) {
                    let pid = Pid::from_raw(i32::try_from(self.0.id()).expect("a PID fits"))
                        .expect("the child PID is positive");
                    let _ = kill_process_group(pid, RawSignal::KILL);
                }
                let _ = self.0.wait();
            }
        }

        let generation = SystemEnv
            .var("TROGONAI_AGENT_BACKGROUND_IDENTITY_GENERATION")
            .expect("the parent set a generation file");
        let ready = SystemEnv
            .var("TROGONAI_AGENT_BACKGROUND_IDENTITY_READY")
            .expect("the parent set a readiness file");
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("trap 'printf 2 > \"$TROGONAI_AGENT_BACKGROUND_IDENTITY_GENERATION\"' TERM; printf ready > \"$TROGONAI_AGENT_BACKGROUND_IDENTITY_READY\"; while :; do /bin/sleep 1; done")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let mut target = Target(command.spawn().expect("the owned target starts"));
        let deadline = Instant::now() + Duration::from_secs(3);
        while !std::path::Path::new(&ready).exists() {
            assert!(Instant::now() < deadline, "the target installed its trap");
            std::thread::sleep(POLL_INTERVAL);
        }
        let processes = NativeBackgroundProcesses::new(Tracer::disabled());
        let pid = target.0.id().to_string();
        let token = processes.capture_token(&pid).expect("the target has an identity");
        processes
            .signal_process(&pid, &token)
            .expect("TERM reached the owned target");
        assert_eq!(std::fs::read_to_string(&generation).expect("the marker exists"), "2");
        let settle = Instant::now() + Duration::from_millis(200);
        while Instant::now() < settle {
            assert!(
                target.0.try_wait().expect("the child can be polled").is_none(),
                "forced cleanup signalled the replacement identity using a stale PID"
            );
            std::thread::sleep(POLL_INTERVAL);
        }
        return;
    }

    let tree = TempTree::new("background-identity-escalation");
    let tools = tree.path("tools");
    std::fs::create_dir(&tools).expect("the isolated query directory is created");
    let generation = tree.path("generation");
    let ready = tree.path("ready");
    std::fs::write(&generation, "1").expect("the starting identity is recorded");
    for (name, script) in [
        (
            "ps",
            "#!/bin/sh\n[ \"$1\" = '-axo' ] && exit 0\nprintf 'Thu Jan 1 00:00:01 1970\\n'\n",
        ),
        (
            "date",
            "#!/bin/sh\n/bin/cat \"$TROGONAI_AGENT_BACKGROUND_IDENTITY_GENERATION\"\n",
        ),
    ] {
        let path = tools.join(name);
        std::fs::write(&path, script).expect("the identity query fixture is written");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .expect("the query fixture is executable");
    }
    let mut helper = Command::new(std::env::current_exe().expect("the test has an executable"))
        .args([TEST_NAME, "--exact", "--nocapture"])
        .env(CHILD_MODE, "1")
        .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
        .env("TROGONAI_AGENT_BACKGROUND_IDENTITY_GENERATION", generation)
        .env("TROGONAI_AGENT_BACKGROUND_IDENTITY_READY", ready)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the identity regression helper starts");
    let deadline = Instant::now() + Duration::from_secs(6);
    while helper.try_wait().expect("the helper can be polled").is_none() {
        if Instant::now() >= deadline {
            let _ = helper.kill();
            let _ = helper.wait();
            panic!("the identity regression helper did not settle");
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    let output = helper.wait_with_output().expect("the helper is reaped");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}
