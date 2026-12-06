use super::*;

fn running(version: &str) -> CurrentBuild<'_> {
    CurrentBuild::new(Channel::Stable, version, "0123456789ab")
}

#[test]
fn a_target_matching_what_is_running_reports_nothing_to_do() {
    let target = Target::stable("0.2.10").expect("a target");

    let result = complete_run_result(
        &running("0.2.10"),
        Channel::Stable,
        WorkerResult {
            target: Some(target),
            error: None,
        },
    )
    .expect("a result");

    assert_eq!(result.outcome, Outcome::UpToDate);
    assert_eq!(result.current, "0.2.10");
    assert_eq!(result.latest, "0.2.10");
}

#[test]
fn a_newer_target_reports_that_it_was_installed() {
    let target = Target::stable("0.2.11").expect("a target");

    let result = complete_run_result(
        &running("0.2.10"),
        Channel::Stable,
        WorkerResult {
            target: Some(target),
            error: None,
        },
    )
    .expect("a result");

    assert_eq!(result.outcome, Outcome::Upgraded);
    assert_eq!(result.current, "0.2.10");
    assert_eq!(result.latest, "0.2.11");
}

#[test]
fn an_older_stable_target_is_reported_as_nothing_to_do_not_as_a_downgrade() {
    let target = Target::stable("v0.0.1").expect("a target");

    let result = complete_run_result(
        &running("0.0.2"),
        Channel::Stable,
        WorkerResult {
            target: Some(target),
            error: None,
        },
    )
    .expect("a result");

    assert_eq!(result.outcome, Outcome::UpToDate);
    assert_eq!(result.current, "0.0.2");
    assert_eq!(result.latest, "0.0.1");
}

#[test]
fn a_worker_that_stopped_reports_why_rather_than_what_it_had_found() {
    let target = Target::stable("0.2.11").expect("a target");

    assert_eq!(
        complete_run_result(
            &running("0.2.10"),
            Channel::Stable,
            WorkerResult {
                target: Some(target),
                error: Some(UpgradeError::DownloadFailed),
            },
        ),
        Err(UpgradeError::DownloadFailed)
    );
}

#[test]
fn a_failure_keeps_the_running_version_and_says_what_went_wrong() {
    let result = failure_result(&running("v0.2.10"), Channel::Stable, UpgradeError::ChecksumMismatch);

    assert_eq!(result.outcome, Outcome::Failed(UpgradeError::ChecksumMismatch));
    assert_eq!(result.current, "0.2.10");
    assert_eq!(result.latest, "");
    assert_eq!(
        result.failure_message(),
        Some("downloaded archive failed integrity check")
    );
}

#[test]
fn a_run_that_reached_no_build_at_all_is_a_fetch_failure() {
    assert_eq!(
        complete_run_result(&running("0.2.10"), Channel::Stable, WorkerResult::default()),
        Err(UpgradeError::FetchFailed)
    );
}
