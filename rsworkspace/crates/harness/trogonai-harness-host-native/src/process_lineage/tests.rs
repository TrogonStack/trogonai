use std::process::Command;

use futures_executor::block_on;

use super::*;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::Stdio;

#[test]
fn targeted_cleanup_distinguishes_live_and_reaped_processes() {
    let mut child = Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("this machine can spawn a process");
    let pid = ProcessId::new(child.id().try_into().expect("a positive pid")).expect("a child process id");
    let live = NativeProcessLineage::snapshot_for(&[pid]);
    child.kill().expect("the owned child can be killed");
    child.wait().expect("the owned child can be reaped");
    assert!(
        live.expect("a live identity can be read")
            .iter()
            .any(|entry| entry.pid == pid)
    );
    for _ in 0..2 {
        assert!(
            NativeProcessLineage::snapshot_for(&[pid])
                .expect("a reaped process is absent rather than unreadable")
                .is_empty()
        );
    }
    let own = NativeProcessLineage::new().own_pid().unwrap();
    let mixed =
        NativeProcessLineage::snapshot_for(&[own, pid]).expect("a vanished selection must not hide a live identity");
    assert_eq!(mixed.len(), 1);
    assert_eq!(mixed[0].pid, own);
}

#[test]
fn the_machine_reports_the_process_doing_the_asking() {
    let lineage = NativeProcessLineage::new();
    let own = lineage.own_pid().expect("a running process has a number");

    let table = block_on(lineage.table()).expect("this machine can be read");
    let mine = table
        .iter()
        .find(|entry| entry.pid == own)
        .expect("the asking process is running");

    assert!(mine.parent.is_some());
    assert!(mine.parent_identity.is_some(), "a live parent is in the same reading");
}

#[test]
fn the_machine_reports_the_group_the_asking_process_is_in() {
    let lineage = NativeProcessLineage::new();
    let own = lineage.own_pid().expect("a running process has a number");

    assert!(matches!(
        block_on(lineage.process_group(own)),
        ProcessGroupState::Found(_)
    ));
}

#[test]
fn a_number_nothing_is_running_under_has_no_group_and_takes_no_signal() {
    let lineage = NativeProcessLineage::new();
    let absent = ProcessId::new(0x7fff_fffe).expect("a static process id");

    assert_eq!(block_on(lineage.process_group(absent)), ProcessGroupState::Vanished);
    assert_eq!(
        block_on(lineage.signal(absent, Signal::Terminate)),
        Err(SignalError::Vanished)
    );
}

#[test]
fn session_inspection_separates_the_callers_session_from_a_new_one() {
    let lineage = NativeProcessLineage::new();
    let own = lineage.own_pid().expect("a running process has a number");
    let SessionState::Found(own_session) = block_on(lineage.session(own)) else {
        panic!("the asking process is in a session");
    };

    let mut detached = Command::new("python3")
        .args([
            "-c",
            "import os,sys,time; os.setsid(); sys.stdout.write('R'); sys.stdout.flush(); time.sleep(5)",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("this machine can spawn python3");
    let mut ready = [0_u8; 1];
    let read = detached.stdout.as_mut().expect("a piped output").read_exact(&mut ready);
    let pid = ProcessId::new(detached.id().try_into().expect("a positive pid")).expect("a static process id");
    let session = block_on(lineage.session(pid));
    let _ = detached.kill();
    let _ = detached.wait();

    read.expect("the child said it was ready");
    assert_eq!(
        session,
        SessionState::Found(SessionId::new(pid.get()).expect("a static session id"))
    );
    assert_eq!(
        trogonai_harness_host::CompletionStanding::of(own_session, session),
        trogonai_harness_host::CompletionStanding::Detached
    );
}

#[test]
fn a_number_nothing_is_running_under_is_in_no_session() {
    let absent = ProcessId::new(0x7fff_fffe).expect("a static process id");

    assert_eq!(
        block_on(NativeProcessLineage::new().session(absent)),
        SessionState::Vanished
    );
}

#[test]
fn every_signal_this_crate_offers_names_one_the_platform_has() {
    assert_eq!(raw_signal(Signal::Terminate), RawSignal::TERM);
    assert_eq!(raw_signal(Signal::Kill), RawSignal::KILL);
    assert_eq!(raw_signal(Signal::Interrupt), RawSignal::INT);
    assert_eq!(raw_signal(Signal::Hangup), RawSignal::HUP);
    assert_eq!(raw_signal(Signal::Quit), RawSignal::QUIT);
    assert_eq!(raw_signal(Signal::Stop), RawSignal::STOP);
    assert_eq!(raw_signal(Signal::Continue), RawSignal::CONT);
}

#[test]
fn a_number_nothing_is_running_under_takes_no_group_signal_either() {
    let lineage = NativeProcessLineage::new();
    let absent = ProcessId::new(0x7fff_fffe).expect("a static process id");

    assert_eq!(
        block_on(lineage.signal_group(absent, Signal::Terminate)),
        Err(SignalError::Vanished)
    );
}

#[test]
fn signalling_the_group_a_spawned_child_leads_reaches_it() {
    let mut child = Command::new("/bin/sleep")
        .arg("5")
        .process_group(0)
        .spawn()
        .expect("this machine can spawn a process");
    let pid = ProcessId::new(child.id().try_into().expect("a positive pid")).expect("a static process id");

    let lineage = NativeProcessLineage::new();
    block_on(lineage.signal_group(pid, Signal::Kill)).expect("the group it leads takes it");

    let status = child.wait().expect("the killed child can be waited on");
    assert!(!status.success(), "SIGKILL ends the process abnormally");
}

#[cfg(target_os = "linux")]
#[test]
fn a_program_name_with_spaces_and_brackets_in_it_does_not_shift_the_fields() {
    let stat = concat!(
        "42 (my ) program) S 17 42 42 0 -1 4194304 ",
        "0 0 0 0 1 2 3 4 20 0 1 0 987654 0 0"
    );
    let entry = parse_linux_stat(ProcessId::new(42).expect("a static process id"), stat).expect("a readable stat line");

    assert_eq!(entry.parent, ProcessId::new(17));
    assert_eq!(entry.identity, ProcessIdentity::StartedAt(987_654));
}

#[cfg(not(target_os = "linux"))]
#[test]
fn a_start_date_with_spaces_in_it_is_read_as_one_stamp() {
    let first = parse_ps_row("  42   17 Mon Sep  1 10:23:45 2026").expect("a readable row");
    let same = parse_ps_row("  42   17 Mon Sep  1 10:23:45 2026").expect("a readable row");
    let later = parse_ps_row("  42   17 Mon Sep  1 10:23:46 2026").expect("a readable row");

    assert_eq!(first.pid, ProcessId::new(42).expect("a static process id"));
    assert_eq!(first.parent, ProcessId::new(17));
    assert_eq!(first.identity, same.identity);
    assert_ne!(first.identity, later.identity);
}

#[cfg(not(target_os = "linux"))]
#[test]
fn a_row_that_is_not_a_process_is_skipped_rather_than_guessed_at() {
    assert!(parse_ps_row("").is_none());
    assert!(parse_ps_row("  PID  PPID STARTED").is_none());
    assert!(parse_ps_row("  42   17").is_none());
    assert!(
        parse_ps_row("   0    0 Mon Sep  1 10:23:45 2026").is_none(),
        "process zero is the kernel, not a process to follow"
    );
}
