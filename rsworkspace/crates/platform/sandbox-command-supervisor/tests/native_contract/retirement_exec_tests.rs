use super::*;
use std::process::Output;

const MARKER: &str = "TROGON_RETIRE_EXEC_TEST";
/// Replaces itself with a new shell, over and over, under one PID.
const REEXEC: &str = "exec /bin/sh -c \"$REEXEC\"";
const REEXEC_ROUNDS: usize = 40;
const REEXEC_WARMUP: Duration = Duration::from_millis(20);
/// A longer environment widens the part of `execve` during which it reads as empty.
const REEXEC_PADDING: usize = 100_000;

/// Kills its child on drop, so a failed assertion leaves no marked process behind for another test.
struct Marked(Child);

#[expect(
    clippy::expect_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
impl Marked {
    fn spawn(program: &str, args: &[&str], value: &str, environment: &[(&str, &str)]) -> Self {
        Self(
            Process::new(program)
                .args(args)
                .env_clear()
                .envs(coverage_environment())
                .envs(environment.iter().copied())
                .env(MARKER, value)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn marked process"),
        )
    }

    fn ended(&mut self) -> bool {
        self.0.try_wait().expect("poll marked process").is_some()
    }
}

impl Drop for Marked {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[expect(
    clippy::expect_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn retire(value: &str, tokens: &[String]) -> Output {
    Process::new(env!("CARGO_BIN_EXE_sandbox-command-supervisor"))
        .args(["--retire-family", "9", &format!("{MARKER}={value}"), "1"])
        .args(tokens)
        .env_clear()
        .envs(coverage_environment())
        .output()
        .expect("run sealed retirement census")
}

/// `execve` empties `/proc/<pid>/environ` until the new image is in place. A census that reads it then
/// must not take the process for an unmarked one.
#[test]
fn a_marked_process_that_keeps_replacing_itself_does_not_escape_retirement() {
    let _custody = TestCustody::enter();
    let padding = "x".repeat(REEXEC_PADDING);
    for round in 0..REEXEC_ROUNDS {
        let value = format!("reexec-{round}");
        let mut marked = Marked::spawn(
            "/bin/sh",
            &["-c", REEXEC],
            &value,
            &[("REEXEC", REEXEC), ("PADDING", &padding)],
        );
        std::thread::sleep(REEXEC_WARMUP);
        assert!(!marked.ended(), "round {round}: the fixture must keep replacing itself");
        let retired = retire(&value, &[]);
        assert!(
            marked.ended(),
            "round {round}: a marked process survived a census that exited {:?}",
            retired.status.code()
        );
        // Another test's hidden environment may leave the family unprovable (5).
        assert!(
            matches!(retired.status.code(), Some(0 | 5)),
            "round {round}: {retired:?}"
        );
        assert!(retired.stdout.is_empty(), "round {round}: {retired:?}");
    }
}

/// A dead thread group leader still answers for its PID while another thread runs, as it does while
/// that thread calls `execve`. Its dead state proves nothing about the process.
#[test]
#[expect(
    clippy::expect_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn a_pinned_process_whose_leader_thread_ended_does_not_escape_retirement() {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir().expect("leader fixture directory");
    let ready = directory.path().join("ready");
    let mut marked = Marked::spawn(
        env!("CARGO_BIN_EXE_supervisor-test-fixture"),
        &["leader-exits", &ready.to_string_lossy()],
        "leader",
        &[],
    );
    let identity = recorded(&ready);
    assert_eq!(identity.pid, marked.0.id());
    let retired = retire("leader", &[format!("{}:{}", identity.pid, identity.start_time)]);
    assert!(
        marked.ended(),
        "a pinned process survived a census that exited {:?}",
        retired.status.code()
    );
    assert!(matches!(retired.status.code(), Some(0 | 5)), "{retired:?}");
    assert!(retired.stdout.is_empty(), "{retired:?}");
}
