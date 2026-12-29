use super::*;

#[test]
fn every_reason_a_host_gives_for_no_answer_reaches_the_agent() {
    for (reason, expected) in [
        (wit::Unavailable::NoServer, Unavailable::NoServer),
        (wit::Unavailable::Starting, Unavailable::Starting),
        (wit::Unavailable::TimedOut, Unavailable::TimedOut),
        (wit::Unavailable::ServerFailed, Unavailable::ServerFailed),
        (wit::Unavailable::Unreadable, Unavailable::Unreadable),
    ] {
        assert_eq!(
            navigation_in(wit::Navigation::Unavailable(reason)),
            Navigation::Unavailable(expected)
        );
        let report = report_in(wit::Report {
            files: Vec::new(),
            unavailable: vec![wit::UnavailableFile {
                path: "/workspace/a.rs".to_owned(),
                reason,
            }],
        });
        assert_eq!(report.unavailable, [(PathBuf::from("/workspace/a.rs"), expected)]);
    }
}

#[test]
fn a_deadline_longer_than_the_contract_holds_is_the_longest_it_can_say() {
    assert_eq!(millis(Duration::from_secs(2)), 2_000);
    assert_eq!(millis(Duration::MAX), u32::MAX);
}
