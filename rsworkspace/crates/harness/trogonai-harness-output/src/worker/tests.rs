use trogonai_harness_types::{ModelRecoveryCause, PausedRecovery, RetryProgress};

use super::*;

fn at(millis: i64) -> UnixMillis {
    UnixMillis::new(millis)
}

fn retrying(cause: ModelRecoveryCause, action: ModelRecoveryAction, attempt: Attempt) -> RouteRecoveryStatus {
    RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(RetryProgress {
        attempt,
        cause,
        action,
        delay: Duration::ZERO,
        deadline: None,
        diagnostic: None,
    }))
}

fn paused(
    cause: ModelRecoveryCause,
    attempt: Attempt,
    required_action: ModelRecoveryRequiredAction,
) -> RouteRecoveryStatus {
    let action = (required_action != ModelRecoveryRequiredAction::None).then_some(ModelRecoveryAction::Paused);
    RouteRecoveryStatus::requiring(
        RouteRecoveryKind::TerminalProviderError(PausedRecovery {
            attempt,
            cause,
            action,
            diagnostic: None,
        }),
        required_action,
    )
}

fn shown(state: &State) -> (String, Tone) {
    match state.projection().expect("something to show") {
        ActivityProjection::TurnThinking { label, tone } => (label, tone),
        other => panic!("the worker row is a line about the turn, not {other:?}"),
    }
}

#[test]
fn a_route_being_retried_says_which_attempt_it_is_on() {
    let mut state = State::new();
    state.set_route_recovery(
        &retrying(
            ModelRecoveryCause::ProviderUnavailable,
            ModelRecoveryAction::RetryingRequest,
            Attempt::new(1, 3),
        ),
        at(1_000),
    );

    assert_eq!(
        shown(&state),
        ("⚠ Provider unavailable · retrying request".to_owned(), Tone::Warning)
    );
}

#[test]
fn a_route_that_came_back_says_so_and_then_takes_itself_down() {
    let mut state = State::new();
    state.set_route_recovery(
        &RouteRecoveryStatus::new(RouteRecoveryKind::AutoRecovered {
            attempt: Attempt::new(3, 3),
        }),
        at(1_000),
    );

    assert_eq!(shown(&state), ("✓ recovered · attempt 3".to_owned(), Tone::Success));
    assert!(!state.expire_transient(at(2_499)));
    assert!(state.expire_transient(at(2_500)));
    assert_eq!(state.projection(), None);
}

#[test]
fn a_recovery_that_counted_nothing_says_only_that_it_recovered() {
    let mut state = State::new();
    state.set_route_recovery(
        &RouteRecoveryStatus::new(RouteRecoveryKind::AutoRecovered {
            attempt: Attempt::new(0, 0),
        }),
        at(0),
    );
    assert_eq!(shown(&state).0, "✓ recovered");

    state.set_route_recovery(
        &RouteRecoveryStatus::new(RouteRecoveryKind::ManualRecoveredWithoutFast),
        at(0),
    );
    assert_eq!(shown(&state).0, "✓ recovered · Fast disabled");
}

#[test]
fn a_line_says_what_the_person_can_do_about_it() {
    let mut state = State::new();
    let cases = [
        (
            retrying(
                ModelRecoveryCause::SystemResumed,
                ModelRecoveryAction::WaitingForConnectivity,
                Attempt::new(2, 10),
            ),
            "⚠ Mac woke from sleep · waiting for connection · esc to pause",
        ),
        (
            paused(
                ModelRecoveryCause::SystemResumed,
                Attempt::new(2, 10),
                ModelRecoveryRequiredAction::ContinueLater,
            ),
            "⚠ Mac woke from sleep · connection still unavailable · recovery paused · \
                 attempt 2 · send a new message when you're ready",
        ),
        (
            paused(
                ModelRecoveryCause::ResponseInterrupted,
                Attempt::new(10, 10),
                ModelRecoveryRequiredAction::InspectUncertainTool,
            ),
            "⚠ Response ended early · recovery paused after 10 attempts · \
                 reopen the session to continue",
        ),
        (
            paused(
                ModelRecoveryCause::ProviderUnavailable,
                Attempt::new(10, 10),
                ModelRecoveryRequiredAction::ChangeRequest,
            ),
            "⚠ Provider unavailable · recovery paused after 10 attempts · \
                 change the request to continue",
        ),
    ];

    for (status, expected) in cases {
        state.set_route_recovery(&status, at(0));
        assert_eq!(shown(&state).0, expected);
    }
}

#[test]
fn a_stopped_recovery_that_asks_nothing_says_nothing_extra() {
    let mut state = State::new();
    state.set_route_recovery(
        &paused(
            ModelRecoveryCause::NetworkInterrupted,
            Attempt::new(10, 10),
            ModelRecoveryRequiredAction::None,
        ),
        at(0),
    );

    assert_eq!(
        shown(&state),
        (
            "⚠ Network interrupted · stopped after 10 attempts".to_owned(),
            Tone::Danger
        )
    );
}

#[test]
fn what_the_provider_said_about_access_stays_until_something_clears_it() {
    let mut state = State::new();
    state.set_api("⚠ API access denied · HTTP 403 · Provider: wafer", Tone::Danger);

    assert!(!state.expire_transient(at(i64::MAX)));
    assert_eq!(
        shown(&state),
        (
            "⚠ API access denied · HTTP 403 · Provider: wafer".to_owned(),
            Tone::Danger
        )
    );
    assert!(state.clear());
    assert_eq!(state.projection(), None);
    assert!(!state.clear());
}

#[test]
fn only_a_route_line_is_taken_down_by_the_route_that_owns_it() {
    let mut state = State::new();
    state.set_api("⚠ API access denied", Tone::Danger);
    assert!(!state.clear_route_recovery());
    assert!(!state.clear_recovered_route());
    assert!(state.projection().is_some());

    state.set_route_recovery(
        &retrying(
            ModelRecoveryCause::RateLimited,
            ModelRecoveryAction::RetryingRequest,
            Attempt::new(1, 5),
        ),
        at(0),
    );
    assert!(
        !state.clear_recovered_route(),
        "a route that has not come back is still worth showing"
    );
    assert!(state.clear_route_recovery());
    assert_eq!(state.projection(), None);
}

#[test]
fn a_route_that_came_back_is_taken_down_the_moment_it_is_asked_for() {
    let mut state = State::new();
    state.set_route_recovery(
        &RouteRecoveryStatus::new(RouteRecoveryKind::ManualRecoveredWithoutFast),
        at(0),
    );
    assert!(state.clear_recovered_route());
    assert_eq!(state.projection(), None);
}

#[test]
fn a_reset_row_says_nothing_and_answers_for_nothing() {
    let mut state = State::new();
    state.set_api("⚠ API access denied", Tone::Danger);
    state.reset();
    assert_eq!(state, State::new());
}

#[test]
fn a_retry_countdown_rewrites_itself_as_the_deadline_approaches() {
    let mut state = State::new();
    state.set_route_recovery(
        &RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(RetryProgress {
            attempt: Attempt::new(1, 3),
            cause: ModelRecoveryCause::ProviderUnavailable,
            action: ModelRecoveryAction::RetryingRequest,
            delay: Duration::from_secs(4),
            deadline: Some(Duration::from_millis(4_000)),
            diagnostic: None,
        })),
        at(0),
    );

    assert!(!state.refresh_route_recovery(Duration::from_millis(0)));
    assert!(state.refresh_route_recovery(Duration::from_millis(1_000)));
    assert_eq!(shown(&state).0, "⚠ Provider unavailable · retrying request in 3s");

    assert!(state.refresh_route_recovery(Duration::from_millis(2_001)));
    assert_eq!(shown(&state).0, "⚠ Provider unavailable · retrying request in 2s");

    assert!(state.refresh_route_recovery(Duration::from_millis(3_750)));
    assert_eq!(shown(&state).0, "⚠ Provider unavailable · retrying request in 1s");

    assert!(state.refresh_route_recovery(Duration::from_millis(4_000)));
    assert_eq!(shown(&state).0, "⚠ Provider unavailable · retrying request");
    assert!(!state.refresh_route_recovery(Duration::from_millis(4_250)));

    state.set_route_recovery(
        &retrying(
            ModelRecoveryCause::ProviderUnavailable,
            ModelRecoveryAction::RetryingRequest,
            Attempt::new(2, 3),
        ),
        at(0),
    );
    assert!(!state.refresh_route_recovery(Duration::from_millis(5_000)));
}

#[test]
fn a_retry_initially_shows_its_delay_independent_of_clock_origin() {
    let mut state = State::new();
    state.set_route_recovery(
        &RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(RetryProgress {
            attempt: Attempt::new(1, 3),
            cause: ModelRecoveryCause::ProviderUnavailable,
            action: ModelRecoveryAction::RetryingRequest,
            delay: Duration::from_secs(4),
            deadline: Some(Duration::from_secs(10_004)),
            diagnostic: None,
        })),
        at(0),
    );

    assert_eq!(shown(&state).0, "⚠ Provider unavailable · retrying request in 4s");
    assert!(!state.refresh_route_recovery(Duration::from_secs(10_000)));
    assert!(state.refresh_route_recovery(Duration::from_secs(10_001)));
    assert_eq!(shown(&state).0, "⚠ Provider unavailable · retrying request in 3s");
}
