use super::*;

#[test]
fn an_upgrade_that_has_not_started_is_still_asking() {
    let state = ProgressState::new();

    assert_eq!(state.snapshot(), Snapshot::default());
    assert_eq!(state.snapshot().phase, Phase::Checking);
}

#[test]
fn a_download_the_server_measured_is_a_different_phase_from_one_it_did_not() {
    let state = ProgressState::new();

    state.mark_download_start(Some(2048));
    assert_eq!(state.snapshot().phase, Phase::DownloadingKnown);
    assert_eq!(state.snapshot().total, 2048);

    state.mark_download_start(None);
    assert_eq!(state.snapshot().phase, Phase::DownloadingUnknown);
    assert_eq!(state.snapshot().total, 0);
}

#[test]
fn a_size_the_server_only_mentions_later_is_still_recorded() {
    let state = ProgressState::new();

    state.mark_download_start(None);
    state.mark_download_progress(512, Some(4096));

    let snapshot = state.snapshot();
    assert_eq!(snapshot.downloaded, 512);
    assert_eq!(snapshot.total, 4096);
    assert_eq!(snapshot.phase, Phase::DownloadingUnknown);
}

#[test]
fn a_download_that_overran_what_was_promised_still_reports_a_whole_download() {
    assert_eq!(progress_percent(0, 200), Some(0));
    assert_eq!(progress_percent(50, 200), Some(25));
    assert_eq!(progress_percent(400, 200), Some(100));
    assert_eq!(progress_percent(u64::MAX, u64::MAX), Some(100));
    assert_eq!(progress_percent(1, 0), None);
}

#[test]
fn nothing_is_shown_while_the_check_is_still_asking() {
    let snapshot = Snapshot::default();

    assert!(status_line(snapshot, "0.1.0", Some("0.2.0")).is_none());
}

#[test]
fn a_build_that_was_found_is_announced_against_the_one_running() {
    let state = ProgressState::new();
    state.mark_update_found();

    assert_eq!(
        status_line(state.snapshot(), "0.1.0", Some("v0.2.0")),
        Some("trogonai-agent 0.1.0 -> 0.2.0".to_owned())
    );
    assert!(status_line(state.snapshot(), "0.1.0", None).is_none());
}

#[test]
fn a_version_that_is_only_the_letter_keeps_the_letter() {
    assert_eq!(version_label("v0.1.0"), "0.1.0");
    assert_eq!(version_label("0.1.0"), "0.1.0");
    assert_eq!(version_label("v"), "v");
    assert_eq!(version_label("V0.1.0"), "V0.1.0");
}

#[test]
fn a_measured_download_counts_and_an_unmeasured_one_only_says_it_is_running() {
    let state = ProgressState::new();

    state.mark_download_start(Some(1000));
    state.mark_download_progress(250, None);
    assert_eq!(status_line(state.snapshot(), "0.1.0", None), Some("25%".to_owned()));

    state.mark_download_start(None);
    assert_eq!(
        status_line(state.snapshot(), "0.1.0", None),
        Some(PROGRESS_LABEL.to_owned())
    );
}

#[test]
fn installing_what_was_measured_reads_as_finished_and_the_rest_does_not() {
    let state = ProgressState::new();

    state.mark_download_start(Some(1000));
    state.mark_finishing();
    assert_eq!(status_line(state.snapshot(), "0.1.0", None), Some("100%".to_owned()));

    state.mark_download_start(None);
    state.mark_finishing();
    assert_eq!(
        status_line(state.snapshot(), "0.1.0", None),
        Some(PROGRESS_LABEL.to_owned())
    );
}

#[test]
fn the_build_being_installed_is_named_only_once_there_is_one() {
    let state = ProgressState::new();
    let mut result = WorkerResult::default();

    assert_eq!(target_label(state.snapshot(), &result), None);

    result.target = Some(Target::stable("v0.2.10").expect("a version"));
    assert_eq!(target_label(state.snapshot(), &result), None);

    state.mark_update_found();
    assert_eq!(target_label(state.snapshot(), &result), Some("0.2.10".to_owned()));
}
