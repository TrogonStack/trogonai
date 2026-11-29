use futures_executor::block_on;

use super::*;

#[test]
fn a_host_with_no_process_lineage_answers_unsupported_everywhere() {
    let lineage = NoProcessLineage;
    let pid = ProcessId::new(1).expect("a static process id");

    assert_eq!(block_on(lineage.table()), Err(LineageError::Unsupported));
    assert_eq!(block_on(lineage.process_group(pid)), ProcessGroupState::Unavailable);
    assert!(block_on(lineage.signal(pid, Signal::Terminate)).is_err());
    assert!(block_on(lineage.signal_group(pid, Signal::Terminate)).is_err());
    assert_eq!(lineage.own_pid(), None);
}

#[test]
fn a_process_nobody_is_running_under_is_not_alive() {
    let lineage = NoProcessLineage;
    let absent = ProcessId::new(0x7fff_fffe).expect("a static process id");

    assert!(!block_on(process_is_alive(&lineage, absent)));
}

#[test]
fn natural_completion_detaches_only_processes_that_left_the_command_session() {
    let command = SessionId::new(500).expect("a static session id");
    let other = SessionId::new(700).expect("a static session id");

    assert_eq!(
        CompletionStanding::of(command, SessionState::Found(command)),
        CompletionStanding::Attached
    );
    assert_eq!(
        CompletionStanding::of(command, SessionState::Found(other)),
        CompletionStanding::Detached
    );
    assert_eq!(
        CompletionStanding::of(command, SessionState::Unavailable),
        CompletionStanding::Attached
    );
    assert_eq!(
        CompletionStanding::of(command, SessionState::Vanished),
        CompletionStanding::Gone
    );
}

#[test]
fn a_host_with_no_process_lineage_cannot_say_which_session_anything_is_in() {
    let pid = ProcessId::new(1).expect("a static process id");

    assert_eq!(block_on(NoProcessLineage.session(pid)), SessionState::Unavailable);
}
