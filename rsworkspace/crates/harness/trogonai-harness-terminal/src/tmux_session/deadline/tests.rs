use std::time::Duration;

use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::{MapEnvironment, NoEnvironment};

use super::*;

#[test]
fn a_deadline_reports_remaining_time_and_then_times_out() {
    let clock = FixedClock::new();
    let deadline = PeerDeadline::init(1_000, &clock, &NoEnvironment);
    assert!(deadline.remaining(&clock).expect("not yet expired") > 0);
    clock.advance(Duration::from_millis(1_000));
    assert_eq!(deadline.remaining(&clock), Err(TmuxPeerTimeoutError));
}

#[test]
fn the_test_override_only_ever_shortens_a_deadline() {
    let clock = FixedClock::new();
    let longer = MapEnvironment::new().with(TEST_DEADLINE_OVERRIDE_VAR, "10000");
    let shorter = MapEnvironment::new().with(TEST_DEADLINE_OVERRIDE_VAR, "1");
    let unparseable = MapEnvironment::new().with(TEST_DEADLINE_OVERRIDE_VAR, "not-a-number");

    let default_only = PeerDeadline::init(1_000, &clock, &NoEnvironment);
    let with_longer_override = PeerDeadline::init(1_000, &clock, &longer);
    let with_shorter_override = PeerDeadline::init(1_000, &clock, &shorter);
    let with_unparseable_override = PeerDeadline::init(1_000, &clock, &unparseable);

    assert_eq!(default_only, with_longer_override);
    assert_eq!(default_only, with_unparseable_override);
    assert!(with_shorter_override.expires_ms < default_only.expires_ms);
}

#[test]
fn a_deadline_never_starts_out_already_expired() {
    let clock = FixedClock::new();
    let zeroed = MapEnvironment::new().with(TEST_DEADLINE_OVERRIDE_VAR, "0");
    let deadline = PeerDeadline::init(1_000, &clock, &zeroed);
    assert!(deadline.remaining(&clock).expect("floored at one millisecond") >= 1);
}

#[test]
fn tmux_marker_arrival_deadlines_follow_authenticated_phase_transitions() {
    assert_eq!(60_000, super::super::MARKER_SHELL_START_DEADLINE_MS);
    assert_eq!(
        super::super::MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS - super::super::MARKER_ACKNOWLEDGEMENT_DELIVERY_MARGIN_MS,
        super::super::MARKER_COMMAND_ARRIVAL_DEADLINE_MS
    );
    assert_eq!(
        super::super::MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS - super::super::MARKER_ACKNOWLEDGEMENT_DELIVERY_MARGIN_MS,
        super::super::MARKER_CONNECTED_FRAME_DEADLINE_MS
    );
    assert_eq!(
        super::super::MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS - super::super::MARKER_ACKNOWLEDGEMENT_DELIVERY_MARGIN_MS,
        super::super::COMMAND_RELEASE_DEADLINE_MS
    );

    let clock = FixedClock::new();
    let mut deadlines = MarkerReceptionDeadlines::init(&clock, &NoEnvironment);
    let awaiting_shell_expiry = deadlines.phase_arrival.expires_ms;
    let _ = deadlines.connected_frame(&clock, &NoEnvironment);
    deadlines.update_after_marker(
        ControlPhase::AwaitingShell,
        ControlPhase::AwaitingShell,
        &clock,
        &NoEnvironment,
    );
    assert_eq!(awaiting_shell_expiry, deadlines.phase_arrival.expires_ms);

    deadlines.phase_arrival.expires_ms -= 1;
    let aged_phase_expiry = deadlines.phase_arrival.expires_ms;
    deadlines.update_after_marker(
        ControlPhase::AwaitingShell,
        ControlPhase::ShellReady,
        &clock,
        &NoEnvironment,
    );
    assert!(deadlines.phase_arrival.expires_ms < aged_phase_expiry);

    let awaiting_command_expiry = deadlines.phase_arrival.expires_ms;
    let _ = deadlines.connected_frame(&clock, &NoEnvironment);
    deadlines.update_after_marker(
        ControlPhase::ShellReady,
        ControlPhase::ShellReady,
        &clock,
        &NoEnvironment,
    );
    assert_eq!(awaiting_command_expiry, deadlines.phase_arrival.expires_ms);
}
