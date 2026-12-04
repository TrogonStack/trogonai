use std::sync::atomic::Ordering;
use std::time::Duration;

use trogonai_harness_host::memory::FixedClock;

use super::*;
use crate::operation_control::CancellationState;
use crate::server_runtime::catalog::McpServerConfig;

fn server_with_timeouts(startup_timeout_ms: u32, operation_timeout_ms: u32) -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        startup_timeout_ms,
        operation_timeout_ms,
        ..McpServerConfig::default()
    })
}

#[test]
fn a_control_with_no_flags_is_not_cancelled() {
    let control = ConnectionControl::default();
    assert!(!control.cancellation().cancelled());
}

#[test]
fn the_runtime_flag_cancels_on_its_own() {
    let retired = AtomicBool::new(true);
    let control = ConnectionControl {
        lifecycle_cancel_flag: Some(&retired),
        ..ConnectionControl::default()
    };
    assert!(control.cancellation().cancelled());
}

#[test]
fn the_caller_flag_cancels_on_its_own() {
    let gave_up = AtomicBool::new(false);
    let control = ConnectionControl {
        cancel_flag: Some(&gave_up),
        ..ConnectionControl::default()
    };
    assert!(!control.cancellation().cancelled());
    gave_up.store(true, Ordering::Release);
    assert!(control.cancellation().cancelled());
}

#[test]
fn an_attempt_is_measured_against_the_operation_deadline_unless_it_says_otherwise() {
    assert_eq!(ConnectionControl::default().timeout, ConnectionTimeout::Operation);
}

#[test]
fn a_startup_deadline_is_the_configured_budget_from_now() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_millis(400));
    assert_eq!(startup_deadline_ms(&clock, 10_000), 10_400);
}

#[test]
fn a_startup_deadline_that_would_run_off_the_end_stops_at_the_end() {
    struct AncientClock;
    impl Clock for AncientClock {
        fn now(&self) -> std::time::SystemTime {
            std::time::SystemTime::UNIX_EPOCH
        }
        fn elapsed(&self) -> Duration {
            Duration::from_millis(u64::MAX)
        }
    }
    assert_eq!(startup_deadline_ms(&AncientClock, 10_000), i64::MAX);
}

#[test]
fn an_operation_attempt_is_handed_back_untouched() {
    let clock = FixedClock::new();
    let control = ConnectionControl {
        deadline_ms: Some(77),
        ..ConnectionControl::default()
    };
    let attempt = connection_attempt_control(control, 10_000, &clock);
    assert_eq!(attempt.deadline_ms, Some(77));
    assert_eq!(attempt.timeout, ConnectionTimeout::Operation);
}

#[test]
fn a_startup_attempt_is_given_the_startup_deadline_once() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_millis(100));
    let control = ConnectionControl {
        timeout: ConnectionTimeout::Startup,
        ..ConnectionControl::default()
    };
    let attempt = connection_attempt_control(control, 2_000, &clock);
    assert_eq!(attempt.deadline_ms, Some(2_100));
    assert_eq!(attempt.timeout, ConnectionTimeout::Operation);

    clock.advance(Duration::from_millis(500));
    let again = connection_attempt_control(attempt, 2_000, &clock);
    assert_eq!(again.deadline_ms, Some(2_100));
}

#[test]
fn an_attempt_with_no_deadline_runs_until_somebody_gives_up() {
    let control = ConnectionControl::default();
    assert_eq!(check_connection_control(&control, i64::MAX), Ok(()));
}

#[test]
fn an_attempt_past_its_deadline_has_timed_out() {
    let control = ConnectionControl {
        deadline_ms: Some(500),
        ..ConnectionControl::default()
    };
    assert_eq!(check_connection_control(&control, 499), Ok(()));
    assert_eq!(
        check_connection_control(&control, 500),
        Err(OperationHaltedError::TimedOut)
    );
}

#[test]
fn cancellation_is_reported_ahead_of_a_deadline_that_also_passed() {
    let retired = AtomicBool::new(true);
    let control = ConnectionControl {
        deadline_ms: Some(0),
        lifecycle_cancel_flag: Some(&retired),
        ..ConnectionControl::default()
    };
    assert_eq!(
        check_connection_control(&control, 1_000),
        Err(OperationHaltedError::Cancelled(CancellationState::RuntimeRetired))
    );
}

#[test]
fn an_operation_deadline_is_the_servers_own_budget_from_now() {
    let clock = FixedClock::new();
    clock.advance(Duration::from_millis(25));
    let server = server_with_timeouts(10_000, 60_000);
    assert_eq!(operation_deadline_ms(&server, &clock), 60_025);
}

#[test]
fn an_elicitation_deadline_does_not_depend_on_which_server_asked() {
    let clock = FixedClock::new();
    assert_eq!(
        elicitation_deadline_ms(&clock),
        i64::from(DEFAULT_ELICITATION_TIMEOUT_MS)
    );
}

#[test]
fn a_subscription_started_outside_a_request_has_only_its_own_budget() {
    let clock = FixedClock::new();
    let server = server_with_timeouts(3_000, 60_000);
    assert_eq!(subscription_startup_deadline_ms(&server, &clock, None), 3_000);
}

#[test]
fn a_subscription_inside_a_request_runs_out_when_the_request_does() {
    let clock = FixedClock::new();
    let server = server_with_timeouts(3_000, 60_000);
    assert_eq!(subscription_startup_deadline_ms(&server, &clock, Some(900)), 900);
    assert_eq!(subscription_startup_deadline_ms(&server, &clock, Some(9_000)), 3_000);
}

#[test]
fn a_request_touching_every_server_gets_the_least_patient_budget() {
    let servers = vec![
        server_with_timeouts(10_000, 30_000),
        server_with_timeouts(10_000, 4_000),
        server_with_timeouts(10_000, 12_000),
    ];
    assert_eq!(catalog_operation_deadline_ms(&servers, 1_000), 5_000);
}

#[test]
fn a_server_nobody_enabled_does_not_shorten_anybody_else() {
    let mut servers = vec![
        server_with_timeouts(10_000, 30_000),
        server_with_timeouts(10_000, 1_000),
    ];
    servers[1].config.enabled = false;
    assert_eq!(catalog_operation_deadline_ms(&servers, 0), 30_000);
}

#[test]
fn with_nothing_enabled_the_contract_default_stands() {
    assert_eq!(
        catalog_operation_deadline_ms(&[], 0),
        i64::from(DEFAULT_OPERATION_TIMEOUT_MS),
    );
}

#[test]
fn startup_timeout_uses_the_configured_budget_or_a_private_override() {
    for timeout_ms in [250, 2_000, 5_000, 30_000, 60_000] {
        assert_eq!(startup_timeout_ms(timeout_ms, None), timeout_ms);
    }
    assert_eq!(startup_timeout_ms(60_000, Some(2_000)), 2_000);
}

#[test]
fn fallback_and_restart_cannot_extend_a_started_operation() {
    let control = ConnectionControl::default().start_at(123, 1_500);
    let later = startup_deadline_at(123, 1_000, None);
    let fallback = control.start_at(later, 30_000);
    let restart = fallback.start_at(later, 60_000);
    assert_eq!(control.deadline_ms, Some(1_623));
    assert_eq!(fallback.deadline_ms, control.deadline_ms);
    assert_eq!(restart.deadline_ms, control.deadline_ms);
}

#[test]
fn startup_deadline_arithmetic_saturates_at_the_end_of_time() {
    assert_eq!(startup_deadline_at(i64::MAX - 1, u32::MAX, None), i64::MAX);
}

#[test]
fn silent_discovery_leaves_initialization_inside_the_original_deadline() {
    let whole = ConnectionControl::default().start_at(0, 1_500);
    let probe = whole.discovery_probe_at(0);
    assert_eq!(probe.deadline_ms, Some(750));
    assert_eq!(whole.deadline_ms, Some(1_500));
    assert_eq!(whole.discovery_probe_at(1_000).deadline_ms, Some(1_250));
}
