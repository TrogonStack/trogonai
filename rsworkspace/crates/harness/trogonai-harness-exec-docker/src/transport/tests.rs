use super::*;
use std::sync::Mutex;

const TEST_GRACE: Duration = Duration::from_millis(20);

#[test]
fn relay_failure_racing_with_command_completion_is_not_reported_as_a_delivery_failure() {
    let polls = Mutex::new(0_u32);
    let result = await_completion(
        TEST_GRACE,
        || None,
        || {
            let mut polls = polls.lock().expect("lock");
            *polls += 1;
            Ok(*polls >= 3)
        },
        || true,
        || false,
        || thread::sleep(Duration::from_millis(1)),
    );
    assert!(
        result.is_none(),
        "a command that completes within the grace window must not fail: {result:?}"
    );
}

#[test]
fn relay_failure_that_outlasts_the_grace_window_is_a_delivery_failure() {
    let result = await_completion(
        TEST_GRACE,
        || None,
        || Ok(false),
        || true,
        || false,
        || thread::sleep(Duration::from_millis(1)),
    );
    assert!(matches!(result, Some(ProcessError::SpawnFailed(ref message))
        if message == "egress relay stopped before the command completed"));
}

#[test]
fn relay_recovering_before_the_grace_window_resets_the_failure_clock() {
    let polls = Mutex::new(0_u32);
    let result = await_completion(
        TEST_GRACE,
        || None,
        || {
            let mut polls = polls.lock().expect("lock");
            *polls += 1;
            Ok(*polls >= 6)
        },
        || {
            let polls = *polls.lock().expect("lock");
            // Flicker failed/ok every tick so the grace clock keeps resetting.
            polls.is_multiple_of(2)
        },
        || false,
        || thread::sleep(Duration::from_millis(1)),
    );
    assert!(
        result.is_none(),
        "a flickering relay signal must not trip the grace window: {result:?}"
    );
}

#[test]
fn cancellation_and_limits_still_take_priority_over_relay_state() {
    let result = await_completion(
        TEST_GRACE,
        || Some(ProcessError::Cancelled),
        || Ok(false),
        || true,
        || false,
        || thread::sleep(Duration::from_millis(1)),
    );
    assert!(matches!(result, Some(ProcessError::Cancelled)));
}
