use super::*;

#[test]
fn a_call_that_says_nothing_about_itself_is_a_success_that_asks_for_nothing() {
    let result = CallResult::default();
    assert_eq!(result.status, CallStatus::Success);
    assert!(result.input_required.is_none());
    assert!(result.into_model_output().is_empty());
}

#[test]
fn a_signal_is_pending_and_asleep_until_somebody_settles_it() {
    let signal = LegacyUrlCompletionSignal::new();
    assert_eq!(signal.status(), LegacyUrlCompletionStatus::Pending);
    assert!(!signal.is_awake());

    signal.set_status(LegacyUrlCompletionStatus::Completed);
    signal.wake();
    assert_eq!(signal.status(), LegacyUrlCompletionStatus::Completed);
    assert!(signal.is_awake());
}

#[test]
fn a_shared_signal_reaches_every_holder() {
    let signal = Arc::new(LegacyUrlCompletionSignal::new());
    let required = InputRequired {
        input_requests_json: "{}".into(),
        legacy_url_phase: LegacyUrlPhase::AwaitCompletion,
        legacy_url_completion_signal: Some(Arc::clone(&signal)),
        ..InputRequired::default()
    };
    signal.set_status(LegacyUrlCompletionStatus::Cancelled);
    assert_eq!(
        required
            .legacy_url_completion_signal
            .as_ref()
            .expect("a signal")
            .status(),
        LegacyUrlCompletionStatus::Cancelled
    );
}
