use trogonai_harness_host::TerminationSource;

use super::{
    CollectedOutput, CollectedTermination, PlannedSignal, TerminationIntent, TerminationProtocol,
    TerminationSignalScope, foreground_supervisor_fallback_deadline_ms, pending_termination_source,
    termination_signal_plan,
};
use crate::command_contract::CommandStatus;

#[test]
fn foreground_supervisor_fallback_leaves_the_parent_two_termination_polls() {
    assert_eq!(foreground_supervisor_fallback_deadline_ms(None), None);
    assert_eq!(foreground_supervisor_fallback_deadline_ms(Some(1000)), Some(1200));
    assert_eq!(
        foreground_supervisor_fallback_deadline_ms(Some(i64::MAX - 100)),
        Some(i64::MAX)
    );
}

#[test]
fn pending_termination_source_makes_supervisor_fallback_timeout_dominant() {
    let deadline_ms = 1000;
    let fallback_deadline_ms = deadline_ms + 200;

    assert_eq!(
        pending_termination_source(TerminationProtocol::ForegroundSupervisor, false, Some(deadline_ms), 999),
        TerminationSource::Natural
    );
    assert_eq!(
        pending_termination_source(TerminationProtocol::ForegroundSupervisor, true, Some(deadline_ms), 1000),
        TerminationSource::Cancelled
    );
    assert_eq!(
        pending_termination_source(
            TerminationProtocol::ForegroundSupervisor,
            false,
            Some(deadline_ms),
            1000
        ),
        TerminationSource::TimedOut
    );
    assert_eq!(
        pending_termination_source(
            TerminationProtocol::ForegroundSupervisor,
            true,
            Some(deadline_ms),
            fallback_deadline_ms
        ),
        TerminationSource::TimedOut
    );
    assert_eq!(
        pending_termination_source(
            TerminationProtocol::ProcessGroup,
            true,
            Some(deadline_ms),
            fallback_deadline_ms
        ),
        TerminationSource::Cancelled
    );
}

#[test]
fn foreground_force_cleanup_preserves_the_supervisor() {
    let timeout = termination_signal_plan(TerminationProtocol::ForegroundSupervisor, TerminationIntent::Force);
    assert_eq!(timeout.scope, TerminationSignalScope::Supervisor);
    assert_eq!(timeout.signal, PlannedSignal::ForegroundSupervisorForce);

    let cancellation = termination_signal_plan(
        TerminationProtocol::ForegroundSupervisor,
        TerminationIntent::Cooperative,
    );
    assert_eq!(cancellation.scope, TerminationSignalScope::ProcessGroup);
    assert_eq!(cancellation.signal, PlannedSignal::Terminate);

    let ordinary = termination_signal_plan(TerminationProtocol::ProcessGroup, TerminationIntent::Force);
    assert_eq!(ordinary.scope, TerminationSignalScope::ProcessGroup);
    assert_eq!(ordinary.signal, PlannedSignal::Kill);
}

#[test]
fn collected_output_and_termination_carry_their_fields() {
    let output = CollectedOutput {
        source: TerminationSource::TimedOut,
        output_incomplete: true,
    };
    assert!(output.output_incomplete);

    let termination = CollectedTermination {
        source: TerminationSource::Cancelled,
        status: CommandStatus::Finished,
        output_incomplete: false,
    };
    assert_eq!(termination.source, TerminationSource::Cancelled);
    assert_eq!(termination.status, CommandStatus::Finished);
    assert_eq!(
        CollectedTermination::indeterminate_wait().status,
        CommandStatus::Indeterminate
    );
}
