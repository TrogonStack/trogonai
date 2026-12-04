use super::*;

fn upgraded() -> UpgradeReport<'static> {
    UpgradeReport::new("0.2.9", "0.2.10", UpgradeStatus::Upgraded)
}

#[test]
fn an_upgrade_that_never_started_says_why_and_nothing_else() {
    let snapshot = UpgradeSnapshot::Failed {
        message: "download failed",
    };

    assert_eq!(snapshot.render(OutputFormat::Text), "error: download failed\n");
    assert_eq!(
        snapshot.render(OutputFormat::Json),
        r#"{"kind":"upgrade","error":"download failed"}"#
    );
}

#[test]
fn a_version_is_reported_the_way_a_person_writes_it_however_the_feed_wrote_it() {
    assert_eq!(
        UpgradeSnapshot::Reported(upgraded()).render_text(),
        "upgraded to v0.2.10\n"
    );
    assert_eq!(
        UpgradeSnapshot::Reported(UpgradeReport::new("0.2.9", "v0.2.10", UpgradeStatus::Upgraded)).render_text(),
        "upgraded to v0.2.10\n"
    );
}

#[test]
fn a_plain_stable_upgrade_says_nothing_about_channels_or_revisions() {
    assert_eq!(
        UpgradeSnapshot::Reported(upgraded().with_revisions("0123456789ab", "")).render_json(),
        r#"{"kind":"upgrade","current":"0.2.9","latest":"0.2.10","status":"upgraded"}"#,
        "a revision nobody can compare against is noise in the document"
    );
}

#[test]
fn a_run_that_found_nothing_newer_still_names_what_is_installed() {
    let snapshot = UpgradeSnapshot::Reported(UpgradeReport::new("0.2.9", "0.2.10", UpgradeStatus::UpToDate));

    assert_eq!(
        snapshot.render_text(),
        "trogonai-agent is already up to date (v0.2.10)\n"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"upgrade","current":"0.2.9","latest":"0.2.10","status":"up_to_date"}"#
    );
}

#[test]
fn an_upgrade_that_did_not_happen_says_so_without_naming_a_cause_it_was_not_given() {
    assert_eq!(
        UpgradeSnapshot::Reported(UpgradeReport::new("0.2.9", "0.2.10", UpgradeStatus::Failed)).render_text(),
        "upgrade failed\n"
    );
}

#[test]
fn two_dev_builds_sharing_a_version_are_told_apart_by_revision() {
    let snapshot = UpgradeSnapshot::Reported(
        UpgradeReport::new("0.3.66", "0.3.66", UpgradeStatus::Upgraded)
            .with_channels(Channel::Dev, Channel::Stable)
            .with_revisions("111111111111", "abcdef0123456789abcdef0123456789abcdef01"),
    );

    assert_eq!(snapshot.render_text(), "upgraded to dev abcdef012345 (v0.3.66)\n");
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"upgrade","current":"0.3.66","latest":"0.3.66","channel":"dev","current_channel":"stable","current_revision":"111111111111","latest_revision":"abcdef0123456789abcdef0123456789abcdef01","status":"upgraded"}"#
    );
}

#[test]
fn a_dev_build_already_current_is_named_by_revision_too() {
    let snapshot = UpgradeSnapshot::Reported(
        UpgradeReport::new("0.3.66", "0.3.66", UpgradeStatus::UpToDate)
            .with_channels(Channel::Dev, Channel::Dev)
            .with_revisions("abcdef012345", "abcdef0123456789"),
    );

    assert_eq!(
        snapshot.render_text(),
        "trogonai-agent dev abcdef012345 is already up to date (v0.3.66)\n"
    );
}

#[test]
fn a_dev_channel_nobody_recorded_a_revision_for_reads_as_a_plain_upgrade() {
    let snapshot = UpgradeSnapshot::Reported(upgraded().with_channels(Channel::Dev, Channel::Stable));

    assert_eq!(snapshot.render_text(), "upgraded to v0.2.10\n");
    assert!(
        snapshot.render_json().contains(r#""channel":"dev""#),
        "the document still says which channel was asked for, since that is why \
             the build changed channels"
    );
}

#[test]
fn a_build_installed_from_one_channel_while_following_another_says_both() {
    let snapshot = UpgradeSnapshot::Reported(upgraded().with_channels(Channel::Stable, Channel::Dev));

    assert!(
        snapshot
            .render_json()
            .contains(r#""channel":"stable","current_channel":"dev""#)
    );
}

#[test]
fn a_revision_is_shortened_to_what_tells_two_builds_apart() {
    assert_eq!(short_revision("abcdef0123456789abcdef"), "abcdef012345");
    assert_eq!(short_revision("abc"), "abc");
    assert_eq!(short_revision(""), "");
}

#[test]
fn a_revision_that_is_not_hexadecimal_is_still_cut_somewhere_it_can_be_printed() {
    assert_eq!(short_revision("ααααααααααααα"), "αααααααααααα");
}

#[test]
fn every_outcome_is_written_the_same_way_in_both_renderings() {
    for status in [UpgradeStatus::Upgraded, UpgradeStatus::UpToDate, UpgradeStatus::Failed] {
        let snapshot = UpgradeSnapshot::Reported(UpgradeReport::new("0.1.0", "0.1.0", status));
        assert!(
            snapshot
                .render_json()
                .contains(&format!(r#""status":"{}""#, status.label()))
        );
    }
}
