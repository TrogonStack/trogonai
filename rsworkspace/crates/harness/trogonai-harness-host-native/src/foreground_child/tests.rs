use futures_executor::block_on;

use super::*;

#[test]
fn a_foreground_child_reports_the_exit_code_it_actually_exited_with() {
    let launcher = NativeForegroundChildren::new(Arc::new(Tracer::disabled()));
    let mut child = block_on(launcher.spawn(Command::new("sh").arg("-c").arg("exit 7")))
        .expect("sh is available on every host this test runs on");
    let term = block_on(child.wait(ForegroundRace::ReadOnly)).expect("a child that ran to completion can be waited on");
    assert_eq!(term, ForegroundTerm::Exited(7));
}

#[test]
fn try_wait_reports_none_without_blocking_while_the_child_still_runs() {
    let launcher = NativeForegroundChildren::new(Arc::new(Tracer::disabled()));
    let mut child = block_on(launcher.spawn(Command::new("sleep").arg("30")))
        .expect("sleep is available on every host this test runs on");
    assert_eq!(
        block_on(child.try_wait()),
        Ok(None),
        "a running child must not be reported as ended"
    );
    block_on(child.terminate());
}

#[test]
fn try_wait_reports_the_exit_code_once_the_child_has_ended() {
    let launcher = NativeForegroundChildren::new(Arc::new(Tracer::disabled()));
    let mut child = block_on(launcher.spawn(Command::new("sh").arg("-c").arg("exit 9")))
        .expect("sh is available on every host this test runs on");
    let term = loop {
        if let Some(term) = block_on(child.try_wait()).expect("a child that ran to completion can be polled") {
            break term;
        }
    };
    assert_eq!(term, ForegroundTerm::Exited(9));
}

#[test]
fn terminate_ends_a_child_that_would_otherwise_keep_running() {
    let launcher = NativeForegroundChildren::new(Arc::new(Tracer::disabled()));
    let mut child = block_on(launcher.spawn(Command::new("sleep").arg("30")))
        .expect("sleep is available on every host this test runs on");
    let target = raw_pid(child.pid()).expect("a spawned child always has a positive pid");
    block_on(child.terminate());
    assert!(
        matches!(rustix::process::test_kill_process(target), Err(Errno::SRCH)),
        "terminate reaps the child, so nothing should answer to its pid any more"
    );
}
