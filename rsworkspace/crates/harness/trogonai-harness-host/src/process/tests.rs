use super::*;

#[test]
fn a_forced_kill_has_not_settled_until_its_window_closes() {
    assert!(!termination_settle_expired(None, 10_000));
    assert!(!termination_settle_expired(Some(5_000), 9_999));
    assert!(termination_settle_expired(Some(5_000), 10_000));
}

#[test]
fn termination_result_follows_the_delivered_signal_source() {
    assert_eq!(
        reconcile_foreground_termination_source(TerminationSource::Natural, Some(1700), 1699),
        TerminationSource::Natural,
    );
    assert_eq!(
        reconcile_foreground_termination_source(TerminationSource::Natural, Some(1700), 2000),
        TerminationSource::TimedOut,
    );
    assert_eq!(
        reconcile_foreground_termination_source(TerminationSource::Cancelled, Some(1700), 2000),
        TerminationSource::Cancelled,
    );
}

#[test]
fn a_pipeline_may_be_fed_stopped_and_killed_independently() {
    let stop = CancelToken::new();
    let kill = CancelToken::new();
    let pipeline = Pipeline::of(vec![Command::new("echo")])
        .fed_with(b"script".to_vec())
        .within(Duration::from_secs(1))
        .stopped_by(stop.clone())
        .killed_by(kill.clone());

    assert_eq!(pipeline.input.as_deref(), Some(b"script".as_slice()));
    assert_eq!(pipeline.deadline, Some(Duration::from_secs(1)));
    stop.cancel();
    assert!(pipeline.cancel.is_cancelled());
    assert!(!pipeline.force.is_cancelled());
}

#[test]
fn a_command_that_must_not_inherit_sees_only_what_it_names() {
    let mut env = BTreeMap::new();
    env.insert("PATH".to_owned(), "/bin".to_owned());
    let command = Command::new("git").with_only(env);

    assert_eq!(command.parent_environment, ParentEnvironment::Cleared);
    assert_eq!(command.env.get("PATH").map(String::as_str), Some("/bin"));
}
