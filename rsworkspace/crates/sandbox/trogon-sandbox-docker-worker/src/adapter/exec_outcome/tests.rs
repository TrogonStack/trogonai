use super::*;

/// States as Docker 29.10.2 and Podman 4.9.3 report them.
#[test]
fn only_an_exec_that_ended_has_an_exit_code() {
    let state = |running, exit_code, pid, can_remove| {
        ended_exit_code(&ExecInspectResponse {
            running: Some(running),
            exit_code,
            pid: Some(pid),
            can_remove: Some(can_remove),
            ..Default::default()
        })
    };
    assert_eq!(state(false, None, 0, false), None, "Docker, not started");
    assert_eq!(state(true, None, 4242, false), None, "Docker, running");
    assert_eq!(state(false, Some(0), 4242, false), Some(0), "Docker, exited 0");
    assert_eq!(state(false, Some(127), 0, false), Some(127), "Docker, failed to start");
    assert_eq!(state(false, Some(0), 0, false), None, "Podman, not started");
    assert_eq!(state(true, Some(0), 4242, false), None, "Podman, running");
    assert_eq!(state(false, Some(0), 0, true), Some(0), "Podman, exited 0");
    assert_eq!(state(false, Some(3), 0, true), Some(3), "Podman, exited 3");
}

#[test]
fn a_kill_that_leaves_a_survivor_is_unconfirmed() {
    let survivor = b"42 1234\n";
    assert!(matches!(
        classify_signal_scan(UnixSignal::Kill, 0, survivor),
        SignalScan::Unconfirmed { survivors, .. } if survivors == vec![FamilyMember { pid: 42, start_time: 1234 }]
    ));
    assert!(matches!(
        classify_signal_scan(UnixSignal::Kill, 3, survivor),
        SignalScan::Unconfirmed { survivors, .. } if survivors.len() == 1
    ));
    assert!(matches!(
        classify_signal_scan(UnixSignal::Kill, 0, b""),
        SignalScan::Signaled { survivors } if survivors.is_empty()
    ));
}

#[test]
fn a_term_reports_survivors_without_claiming_they_ended() {
    let survivor = b"42 1234\n";
    assert!(matches!(
        classify_signal_scan(UnixSignal::Term, 0, survivor),
        SignalScan::Signaled { survivors } if survivors.len() == 1
    ));
    assert!(matches!(
        classify_signal_scan(UnixSignal::Term, 1, survivor),
        SignalScan::Unconfirmed { .. }
    ));
    assert!(matches!(
        classify_signal_scan(UnixSignal::Term, 1, b""),
        SignalScan::Nothing
    ));
}

#[test]
fn malformed_or_excessive_process_lists_are_refused() {
    assert!(matches!(
        classify_signal_scan(UnixSignal::Kill, 0, b"not-a-pid 12\n"),
        SignalScan::Unconfirmed { .. }
    ));
    assert!(matches!(
        classify_signal_scan(UnixSignal::Kill, 0, b"42 0\n"),
        SignalScan::Unconfirmed { .. }
    ));
    let mut many = Vec::new();
    for pid in 2..=(MAX_FAMILY_MEMBERS as u32 + 2) {
        many.extend_from_slice(format!("{pid} 1\n").as_bytes());
    }
    assert!(matches!(
        classify_signal_scan(UnixSignal::Kill, 0, &many),
        SignalScan::Unconfirmed { .. }
    ));
}
