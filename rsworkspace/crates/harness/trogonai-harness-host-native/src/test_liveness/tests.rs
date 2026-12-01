use std::thread;
use std::time::{Duration, Instant};

use super::*;

#[test]
fn our_own_unreaped_child_is_not_counted_as_gone() {
    let mut child = Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .expect("sh is available on this host");
    let pid = i32::try_from(child.id()).expect("a positive pid");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !is_zombie(pid) {
        assert!(Instant::now() < deadline, "the child never exited");
        thread::sleep(Duration::from_millis(5));
    }

    assert!(
        !ended_or_awaiting_another_reaper(pid),
        "a zombie this process has yet to reap was not cleaned up"
    );
    child.wait().expect("reaped");
    assert!(ended_or_awaiting_another_reaper(pid));
}

#[test]
fn a_killed_orphan_waiting_on_another_reaper_is_counted_as_gone() {
    // `sh` starts a sleeper and exits, so the sleeper is reparented to
    // whatever reaps orphans here, never to this test.
    let output = Command::new("sh")
        .args(["-c", "sleep 30 >/dev/null 2>&1 & echo $!"])
        .output()
        .expect("sh is available on this host");
    let pid: i32 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .expect("the orphan's pid");
    let native = rustix::process::Pid::from_raw(pid).expect("a positive pid");
    assert!(!ended_or_awaiting_another_reaper(pid), "the orphan is still running");

    rustix::process::kill_process(native, rustix::process::Signal::KILL).expect("kill");

    let deadline = Instant::now() + Duration::from_secs(1);
    while !ended_or_awaiting_another_reaper(pid) {
        assert!(
            Instant::now() < deadline,
            "a killed orphan must count as gone whether or not it was reaped yet"
        );
        thread::sleep(Duration::from_millis(5));
    }
}
