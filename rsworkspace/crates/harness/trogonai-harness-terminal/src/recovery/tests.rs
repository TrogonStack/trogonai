use super::*;

fn facts(record: RecordEvidence) -> RecoveryFacts {
    RecoveryFacts {
        record,
        lifecycle: Lifecycle::Running,
        termination_present: false,
        host: HostEvidence::PresentSame,
        process: ProcessEvidence::Matched,
        checkpoint: CheckpointEvidence::ValidContiguous,
    }
}

#[test]
fn a_record_that_cannot_be_read_is_set_aside_rather_than_restarted() {
    for record in [
        RecordEvidence::Missing,
        RecordEvidence::Partial,
        RecordEvidence::Corrupt,
        RecordEvidence::Unsupported,
    ] {
        let decision = reconcile(facts(record));
        assert_eq!(decision.disposition, Disposition::IsolateCorrupt);
        assert_eq!(decision.lifecycle, Lifecycle::Lost);
    }
}

#[test]
fn a_session_is_kept_live_only_behind_the_host_that_had_it() {
    assert_eq!(
        reconcile(facts(RecordEvidence::Valid)).disposition,
        Disposition::RetainLive
    );

    let elsewhere = RecoveryFacts {
        host: HostEvidence::Absent,
        checkpoint: CheckpointEvidence::Missing,
        ..facts(RecordEvidence::Valid)
    };
    let decision = reconcile(elsewhere);
    assert_eq!(decision.disposition, Disposition::MarkLost);
    assert_eq!(decision.lifecycle, Lifecycle::Lost);

    let someone_else = RecoveryFacts {
        lifecycle: Lifecycle::Starting,
        process: ProcessEvidence::Mismatched,
        checkpoint: CheckpointEvidence::Disconnected,
        ..facts(RecordEvidence::Valid)
    };
    let decision = reconcile(someone_else);
    assert_eq!(decision.disposition, Disposition::MarkLost);
    assert_eq!(decision.screen_unavailable, Some(ScreenUnavailableReason::RawGap));
}

#[test]
fn a_machine_that_cannot_say_decides_nothing() {
    let decision = reconcile(RecoveryFacts {
        process: ProcessEvidence::Unavailable,
        ..facts(RecordEvidence::Valid)
    });
    assert_eq!(decision.disposition, Disposition::Unavailable);
    assert_eq!(decision.lifecycle, Lifecycle::Running);
}

#[test]
fn a_child_that_ended_is_written_down_as_ended_and_one_already_over_is_left_alone() {
    let decision = reconcile(RecoveryFacts {
        termination_present: true,
        host: HostEvidence::Absent,
        process: ProcessEvidence::Missing,
        checkpoint: CheckpointEvidence::RetentionEvicted,
        ..facts(RecordEvidence::Valid)
    });
    assert_eq!(decision.disposition, Disposition::FinalizeExited);
    assert_eq!(decision.lifecycle, Lifecycle::Exited);
    assert_eq!(
        decision.screen_unavailable,
        Some(ScreenUnavailableReason::RetentionEvicted)
    );

    let decision = reconcile(RecoveryFacts {
        lifecycle: Lifecycle::Closed,
        host: HostEvidence::Absent,
        process: ProcessEvidence::Missing,
        checkpoint: CheckpointEvidence::Corrupt,
        ..facts(RecordEvidence::Valid)
    });
    assert_eq!(decision.disposition, Disposition::RetainFinal);
    assert_eq!(decision.lifecycle, Lifecycle::Closed);
}
