#[cfg(target_os = "linux")]
use std::os::unix::net::UnixStream;
use std::process::Command;
#[cfg(target_os = "linux")]
use std::thread;
use std::time::{Duration, Instant};

use super::LeaderWait;

/// Long enough that a wait sleeping it out fails the test by a wide margin.
const NEVER: Duration = Duration::from_secs(60);
/// Far more than waking takes, and far less than [`NEVER`].
const PROMPTLY: Duration = Duration::from_secs(10);

/// Runs `sleep seconds`, and asserts that `pause` on its watch returns promptly.
fn pauses_briefly(seconds: &str, pause: impl FnOnce(&LeaderWait)) {
    let mut child = Command::new("sleep").arg(seconds).spawn().expect("sleep starts");
    let watch = LeaderWait::watch(&child);

    let started = Instant::now();
    pause(&watch);
    let elapsed = started.elapsed();

    let _ = child.kill();
    let _ = child.wait();
    assert!(elapsed < PROMPTLY, "{elapsed:?}");
}

#[test]
fn running_out_of_time_ends_the_wait() {
    pauses_briefly("30", |watch| watch.pause(None, Some(Duration::from_millis(50)), NEVER));
}

#[cfg(target_os = "linux")]
#[test]
fn a_leader_exiting_ends_the_wait() {
    pauses_briefly("0.1", |watch| watch.pause(None, None, NEVER));
}

#[cfg(target_os = "linux")]
#[test]
fn a_stop_ends_the_wait_on_a_command_still_running() {
    let (wake, woken) = UnixStream::pair().expect("a socket pair");
    let stopper = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        drop(wake);
    });

    pauses_briefly("30", |watch| watch.pause(Some(&woken), None, NEVER));

    stopper.join().expect("the stopper finishes");
}
