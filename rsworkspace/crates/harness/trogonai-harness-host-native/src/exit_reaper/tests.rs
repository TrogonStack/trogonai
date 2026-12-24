use std::io::{PipeReader, Read as _, pipe};
use std::os::fd::OwnedFd;

use super::*;

/// A stand-in for the helper: its end to read, and the host's end to write.
fn told() -> (PipeReader, ChildStdin) {
    let (read, write) = pipe().expect("a pipe");
    (read, ChildStdin::from(OwnedFd::from(write)))
}

fn what_was_said(mut read: PipeReader, input: ChildStdin) -> String {
    drop(input);
    let mut said = String::new();
    read.read_to_string(&mut said).expect("the messages are text");
    said
}

/// Runs the helper's script over `messages` and reports whether the group it
/// was told about, as `{}`, is still running afterwards.
fn survives(messages: &str) -> bool {
    let mut server = Command::new("sleep")
        .arg("60")
        .process_group(0)
        .spawn()
        .expect("sleep is on the machine");
    let Helper::Listening { mut child, mut input } = start() else {
        panic!("sh is on the machine");
    };
    let written = input.write_all(messages.replace("{}", &server.id().to_string()).as_bytes());
    drop(input);
    let finished = child.wait();
    let survived = matches!(server.try_wait(), Ok(None));
    let _ = server.kill();
    let _ = server.wait();
    written.expect("the helper is listening");
    finished.expect("the helper ends");
    survived
}

#[test]
fn a_server_names_itself_before_the_host_confirms_it() {
    let (read, mut input) = told();
    let (spawned, confirmed) = spawn_told(&mut input, Command::new("true"), |mut os| os.spawn());
    let mut child = spawned.expect("true is on the machine");
    child.wait().expect("the child is reaped");

    confirmed.expect("the pipe is open");
    let id = child.id();
    assert_eq!(what_was_said(read, input), format!("={id}\n+{id}\n"));
}

#[test]
fn a_program_that_cannot_be_run_is_taken_back() {
    let (read, mut input) = told();
    let (spawned, taken_back) = spawn_told(&mut input, Command::new("trogonai-no-such-server"), |mut os| os.spawn());

    assert!(spawned.is_err());
    taken_back.expect("the pipe is open");
    let said = what_was_said(read, input);
    assert!(said.starts_with('=') && said.ends_with("\n!\n"), "{said:?}");
}

#[test]
fn a_helper_that_is_gone_does_not_stop_the_server() {
    let (read, mut input) = told();
    drop(read);
    let (spawned, confirmed) = spawn_told(&mut input, Command::new("true"), |mut os| os.spawn());

    assert!(
        spawned
            .expect("true is on the machine")
            .wait()
            .expect("it ends")
            .success()
    );
    assert!(confirmed.is_err());
}

#[test]
fn the_helper_ends_a_server_whether_or_not_it_was_confirmed() {
    assert!(!survives("={}\n"));
    assert!(!survives("={}\n+{}\n"));
}

#[test]
fn the_helper_leaves_a_group_that_was_taken_back_or_reaped_alone() {
    assert!(survives("={}\n!\n"));
    assert!(survives("={}\n+{}\n-{}\n"));
}
