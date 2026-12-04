use std::io::Read as _;
use std::time::{Duration, Instant};

use futures_executor::block_on;
use trogonai_harness_host::foreground_child::{ForegroundRace, ForegroundTerm};

use trogon_std::env::{ReadEnv as _, SystemEnv};

use super::*;
use crate::pty::{self, Pty};

/// Selects the re-exec'd child body below, and carries the shell
/// fragment it should hand [`run_launcher_tail`].
const CHILD_MARKER_VAR: &str = "TROGONAI_AGENT_LAUNCHER_TAIL_TEST_CHILD";

/// The fully qualified name this test is filtered back in by, once it
/// re-execs itself. Kept as one constant so a rename of the test
/// function cannot silently desync it from the filter that finds it.
const THIS_TEST_NAME: &str = "launcher_tail::tests::a_launcher_tail_hands_a_real_command_the_terminal_it_prepared";

/// Printed to the child's own standard error, which [`pty::spawn_piped`]
/// pipes back here rather than to the pty, before it ever calls
/// [`run_launcher_tail`]. `--exact` filtering a test binary down to one
/// test by name is usually reliable, but a filter that matched nothing
/// exits `0` same as a passing run; reading this sentinel back is what
/// tells the two apart, rather than trusting a clean exit status alone.
const CHILD_STARTED_SENTINEL: &str = "trogonai-launcher-tail-test-child-started\n";

/// How long the parent side gives the whole re-exec'd dance before it
/// gives up and kills it outright, so a hang here fails the test loudly
/// within a bounded time instead of blocking the suite forever.
const CHILD_TIMEOUT: Duration = Duration::from_secs(10);

/// Exercises [`run_launcher_tail`] against a real pty and a real spawned
/// command, end to end.
///
/// The pty master is drained on its own thread for the whole run, and
/// that ordering is load-bearing. On Darwin a session leader's exit
/// (`proc_exit`) calls `ttywait` on its controlling terminal and does
/// not revoke the tty until the output queue is empty. The re-exec'd
/// child below is that session leader, and `printf hi` leaves two
/// bytes in the slave's output queue that only a read on the master
/// takes out. An earlier shape of this test read the master only after
/// `child.wait()` returned, so the child sat inside exit (`ps` state
/// `Es`, its `sh` already reaped) waiting for a read this side would
/// not issue until the child had exited. [`CHILD_TIMEOUT`]'s watchdog
/// could not help: a process already in exit has nothing left for
/// `SIGKILL` to interrupt. Closing the master released it at once,
/// which is what pointed at the queue rather than at the sandbox the
/// hang was first blamed on. Linux does not wait for the queue on exit,
/// which is why the old ordering was never caught there.
#[test]
fn a_launcher_tail_hands_a_real_command_the_terminal_it_prepared() {
    if let Ok(marker) = SystemEnv.var(CHILD_MARKER_VAR) {
        run_as_the_re_exec_d_child(&marker);
    }

    let Pty { master, slave } = pty::open_pty().expect("a pty is available on this host");
    let mut command = Command::new(
        std::env::current_exe()
            .expect("a test binary always knows its own path")
            .to_string_lossy()
            .into_owned(),
    );
    command.args = vec![
        THIS_TEST_NAME.to_owned(),
        "--exact".to_owned(),
        "--nocapture".to_owned(),
    ];
    command.env.insert(CHILD_MARKER_VAR.to_owned(), "printf hi".to_owned());

    let mut piped = pty::spawn_piped(&command, slave).expect("this test binary can always re-exec itself");
    let child_pid = piped.child.id();

    // Started before anything below waits on the child: the child's own
    // exit waits for this read (see the doc comment above).
    let drained = std::thread::spawn(move || drain_master(master, CHILD_TIMEOUT));

    // A watchdog outside the child's own process group, so a hang in the
    // dance itself kills the whole group rather than leaving the test
    // blocked on `read_to_string` (which will not see end-of-file until
    // every holder of the pipe's write end is gone) or on `child.wait()`.
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(CHILD_TIMEOUT);
        if let Some(pid) = rustix::process::Pid::from_raw(i32::try_from(child_pid).expect("a pid fits in an i32")) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    });

    let mut reported = String::new();
    piped
        .stderr
        .read_to_string(&mut reported)
        .expect("the re-exec'd child's standard error can always be read");
    assert!(
        reported.contains(CHILD_STARTED_SENTINEL),
        "the re-exec'd process never reached run_launcher_tail at all, most likely \
         because THIS_TEST_NAME no longer matches this test's real path: {reported:?}"
    );

    let status = piped.child.wait().expect("the re-exec'd test process ends on its own");
    assert!(
        status.success(),
        "run_launcher_tail did not hand the command a clean run: {status:?}, stderr: {reported:?}"
    );

    let collected = drained.join().expect("the master reader has no reason to panic");
    assert!(
        collected.windows(2).any(|w| w == b"hi"),
        "the spawned command's own output should have reached the pty master: {collected:?}"
    );

    // The watchdog thread outlives a passing test harmlessly (it either
    // already fired and this assertion above would have failed first, or
    // it is still sleeping and the process will exit before it wakes);
    // nothing here waits on it.
    drop(watchdog);
}

/// Reads `master` until the slave side has no writers left, or `budget`
/// runs out.
///
/// The master is non-blocking ([`pty::open_pty`] sets `O_NONBLOCK`), so
/// an empty queue is `EAGAIN` and a short sleep, not a block. Once the
/// last slave descriptor closes, Darwin answers the master with `EIO`
/// and Linux with either `EIO` or end-of-file; all three end the read.
fn drain_master(master: OwnedFd, budget: Duration) -> Vec<u8> {
    let mut collected = Vec::new();
    let mut buffer = [0_u8; 64];
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        match rustix::io::read(&master, &mut buffer) {
            Ok(0) => break,
            Ok(count) => collected.extend_from_slice(&buffer[..count]),
            Err(errno) if errno == rustix::io::Errno::AGAIN || errno == rustix::io::Errno::WOULDBLOCK => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
    collected
}

/// What the re-exec'd child actually runs, standing in for the
/// terminal launcher's future entry point: report that it got this far, call
/// [`run_launcher_tail`] with `marker` as the command to run, hand the
/// result the terminal the same way the composition layer will, wait
/// for it, and exit with its outcome. There is no control channel this
/// slice builds for reporting anything richer back to the parent test.
fn run_as_the_re_exec_d_child(marker: &str) -> ! {
    eprint!("{CHILD_STARTED_SENTINEL}");
    let outcome = run_launcher_tail(TerminalSize::new(24, 80), Command::new("sh").arg("-c").arg(marker));
    let mut child = match outcome {
        Ok(child) => child,
        Err(_) => std::process::exit(2),
    };
    if block_on(child.hand_terminal()).is_err() {
        std::process::exit(3);
    }
    std::process::exit(match block_on(child.wait(ForegroundRace::ReadOnly)) {
        Ok(ForegroundTerm::Exited(0)) => 0,
        _ => 4,
    });
}
