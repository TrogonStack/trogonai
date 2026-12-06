use super::*;

fn asked() -> NotificationPolicyInput {
    NotificationPolicyInput::default()
}

#[test]
fn the_default_ask_is_tell_me_when_it_ends_and_nothing_else() {
    let policy = NotificationPolicy::validated(asked()).expect("the default ask is valid");
    assert_eq!(policy.terminal, TerminalEvents::default());
    assert!(policy.milestones.is_empty());
    assert_eq!(policy.stop_conditions, vec![StopCondition::Terminal]);
}

#[test]
fn asking_for_reports_over_a_duration_ends_them_when_the_duration_does() {
    let policy = NotificationPolicy::validated(NotificationPolicyInput {
        report_interval_ms: Some(1000),
        report_duration_ms: Some(5000),
        stop_conditions: Vec::new(),
        ..asked()
    })
    .expect("a bounded run of reports is valid");
    assert_eq!(policy.stop_conditions, vec![StopCondition::DurationElapsed]);
}

#[test]
fn a_duration_stop_that_was_asked_for_is_not_added_a_second_time() {
    let policy = NotificationPolicy::validated(NotificationPolicyInput {
        report_interval_ms: Some(1000),
        report_duration_ms: Some(5000),
        stop_conditions: vec![StopCondition::Terminal, StopCondition::DurationElapsed],
        ..asked()
    })
    .expect("naming the stop yourself is valid");
    assert_eq!(
        policy.stop_conditions,
        vec![StopCondition::Terminal, StopCondition::DurationElapsed]
    );
}

#[test]
fn a_duration_stop_with_no_duration_behind_it_is_refused() {
    assert_eq!(
        NotificationPolicy::validated(NotificationPolicyInput {
            stop_conditions: vec![StopCondition::DurationElapsed],
            ..asked()
        }),
        Err(ValidationError::InvalidNotificationPolicy)
    );
}

#[test]
fn a_duration_with_no_interval_behind_it_is_refused() {
    assert_eq!(
        NotificationPolicy::validated(NotificationPolicyInput {
            report_duration_ms: Some(5000),
            ..asked()
        }),
        Err(ValidationError::InvalidNotificationPolicy)
    );
}

#[test]
fn a_zero_interval_or_a_zero_duration_is_refused() {
    assert_eq!(
        NotificationPolicy::validated(NotificationPolicyInput {
            report_interval_ms: Some(0),
            ..asked()
        }),
        Err(ValidationError::InvalidNotificationPolicy)
    );
    assert_eq!(
        NotificationPolicy::validated(NotificationPolicyInput {
            report_interval_ms: Some(1000),
            report_duration_ms: Some(0),
            ..asked()
        }),
        Err(ValidationError::InvalidNotificationPolicy)
    );
}

#[test]
fn the_same_milestone_or_stop_condition_twice_is_refused() {
    assert_eq!(
        NotificationPolicy::validated(NotificationPolicyInput {
            milestones: vec!["first".to_owned(), "first".to_owned()],
            ..asked()
        }),
        Err(ValidationError::DuplicateMilestone)
    );
    assert_eq!(
        NotificationPolicy::validated(NotificationPolicyInput {
            stop_conditions: vec![StopCondition::Terminal, StopCondition::Terminal],
            ..asked()
        }),
        Err(ValidationError::DuplicateStopCondition)
    );
}

#[test]
fn a_milestone_nobody_could_name_is_refused_and_so_is_more_than_will_fit() {
    assert_eq!(
        NotificationPolicy::validated(NotificationPolicyInput {
            milestones: vec![String::new()],
            ..asked()
        }),
        Err(ValidationError::InvalidName)
    );
    assert_eq!(
        NotificationPolicy::validated(NotificationPolicyInput {
            milestones: (0..=MAX_MILESTONES).map(|n| n.to_string()).collect(),
            ..asked()
        }),
        Err(ValidationError::InvalidNotificationPolicy)
    );
}
