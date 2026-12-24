use trogonai_harness_host::memory::{FixedExecutable, ScriptedReply, ScriptedTransport};

use super::*;
use crate::fixture::{Fixture, running, serving_a_release};

#[test]
fn a_check_that_has_not_run_says_nothing_and_has_nothing_to_redraw() {
    let upgrade = AutoUpgrade::new();

    assert_eq!(upgrade.state(), State::Idle);
    assert_eq!(upgrade.channel(), Channel::Stable);
    assert_eq!(upgrade.latest_version(), "");
    assert_eq!(upgrade.status_label(), "");
    assert!(!upgrade.take_render_dirty());
}

#[test]
fn only_a_stage_the_check_actually_left_asks_for_a_redraw() {
    let upgrade = AutoUpgrade::new();

    upgrade.set_state(State::Checking);
    assert!(upgrade.take_render_dirty());

    upgrade.set_state(State::Checking);
    assert!(!upgrade.take_render_dirty());

    upgrade.set_state(State::Waiting);
    assert!(upgrade.take_render_dirty());
}

#[test]
fn asking_whether_to_redraw_answers_once_per_change() {
    let upgrade = AutoUpgrade::new();

    upgrade.set_state(State::Downloading);
    assert!(upgrade.take_render_dirty());
    assert!(!upgrade.take_render_dirty());
}

#[test]
fn the_version_being_fetched_is_named_in_the_line_about_fetching_it() {
    let upgrade = AutoUpgrade::new();

    upgrade.set_latest_version("v1.4.2");
    upgrade.set_state(State::Downloading);

    assert_eq!(upgrade.latest_version(), "1.4.2");
    assert_eq!(upgrade.status_label(), "upgrading to 1.4.2...");
}

#[test]
fn a_finished_upgrade_says_how_to_pick_it_up_and_a_failed_one_says_it_failed() {
    let upgrade = AutoUpgrade::new();

    upgrade.set_state(State::Ready);
    assert_eq!(upgrade.status_label(), "update ready: ctrl+g to reload");

    upgrade.set_state(State::Failed);
    assert_eq!(upgrade.status_label(), "upgrade failed");
}

#[test]
fn a_version_longer_than_the_label_is_cut_where_a_character_ends() {
    let upgrade = AutoUpgrade::new();

    upgrade.set_latest_version("0.0.1-rcé-with-a-very-long-suffix-nobody-would-publish");

    let reported = upgrade.latest_version();
    assert!(reported.len() <= MAX_VERSION_LABEL_BYTES);
    assert!(reported.starts_with("0.0.1-rcé-"));
}

#[test]
fn the_channel_a_check_reads_from_is_the_one_last_configured() {
    let upgrade = AutoUpgrade::new();

    upgrade.configure_channel(Channel::Dev);

    assert_eq!(upgrade.channel(), Channel::Dev);
}

#[test]
fn a_relaunch_request_is_handed_over_once() {
    let upgrade = AutoUpgrade::new();

    assert!(upgrade.take_relaunch_request().is_none());

    upgrade.request_relaunch("/usr/local/bin/trogonai");
    let taken = upgrade.take_relaunch_request().expect("a request was made");

    assert_eq!(taken.executable_path(), Path::new("/usr/local/bin/trogonai"));
    assert!(upgrade.take_relaunch_request().is_none());
}

#[test]
fn a_relaunch_request_on_dev_owns_its_path_and_previous_revision() {
    let revision = "1111111111111111111111111111111111111111";
    let fixture = Fixture::new(ScriptedTransport::new());
    let upgrade = AutoUpgrade::new();
    upgrade.configure_channel(Channel::Dev);
    upgrade.stop();
    futures_executor::block_on(upgrade.run_loop(&fixture.host(), &CurrentBuild::new(Channel::Dev, "0.2.10", revision)));

    upgrade.request_relaunch("/tmp/trogonai");
    let taken = upgrade.take_relaunch_request().expect("a request was made");

    assert_eq!(taken.executable_path(), Path::new("/tmp/trogonai"));
    assert_eq!(taken.previous_revision(), Some(revision));
    assert!(upgrade.take_relaunch_request().is_none());
}

#[test]
fn a_relaunch_request_on_stable_carries_no_previous_revision() {
    let revision = "1111111111111111111111111111111111111111";
    let fixture = Fixture::new(ScriptedTransport::new());
    let upgrade = AutoUpgrade::new();
    upgrade.stop();
    futures_executor::block_on(
        upgrade.run_loop(&fixture.host(), &CurrentBuild::new(Channel::Stable, "0.2.10", revision)),
    );

    upgrade.request_relaunch("/usr/local/bin/trogonai");
    let taken = upgrade.take_relaunch_request().expect("a request was made");

    assert!(taken.previous_revision().is_none());
}

#[test]
fn a_binary_built_in_a_working_tree_is_left_alone() {
    assert!(is_development_build_path(Path::new(
        "/home/dev/trogonai/zig-out/bin/trogonai"
    )));
    assert!(is_development_build_path(Path::new(
        "C:\\src\\trogonai\\zig-out\\bin\\trogonai.exe"
    )));
    assert!(is_development_build_path(Path::new(
        "/work/trogonai/target/debug/trogonai"
    )));
    assert!(is_development_build_path(Path::new(
        "/work/trogonai/target/release/trogonai"
    )));
    assert!(is_development_build_path(Path::new(
        "C:\\src\\trogonai\\target\\debug\\trogonai.exe"
    )));
    assert!(!is_development_build_path(Path::new("/usr/local/bin/trogonai")));
}

#[test]
fn a_binary_built_in_a_working_tree_turns_the_background_check_off() {
    assert!(!should_enable_for(&FixedExecutable::at(
        "/home/dev/trogonai/zig-out/bin/trogonai"
    )));
    assert!(should_enable_for(&FixedExecutable::at("/usr/local/bin/trogonai")));
}

#[test]
fn a_host_that_will_not_say_where_trogonai_is_leaves_the_background_check_on() {
    assert!(should_enable_for(&FixedExecutable::unknown()));
}

#[test]
fn a_check_that_finds_a_newer_build_installs_it_and_reports_it_ready() {
    let fixture = Fixture::new(serving_a_release());
    let upgrade = AutoUpgrade::new();

    futures_executor::block_on(upgrade.run_once(&fixture.host(), &running("0.2.10")));

    assert_eq!(upgrade.state(), State::Ready);
    assert_eq!(upgrade.latest_version(), "0.2.11");
    assert_eq!(
        fixture.files.snapshot("/usr/local/bin/trogonai"),
        Some("the newer trogonai".to_owned())
    );
}

#[test]
fn a_check_that_finds_nothing_newer_leaves_the_state_where_it_found_it() {
    let fixture = Fixture::new(serving_a_release());
    let upgrade = AutoUpgrade::new();

    futures_executor::block_on(upgrade.run_once(&fixture.host(), &running("0.2.11")));

    assert_eq!(upgrade.state(), State::Idle);
    assert_eq!(upgrade.latest_version(), "");
    assert_eq!(
        fixture.files.snapshot("/usr/local/bin/trogonai"),
        Some("the older trogonai".to_owned())
    );
}

#[test]
fn a_check_that_cannot_reach_the_release_host_says_nothing_about_it() {
    let fixture = Fixture::new(ScriptedTransport::new().answering(ScriptedReply::new(503)));
    let upgrade = AutoUpgrade::new();
    upgrade.set_state(State::Checking);

    futures_executor::block_on(upgrade.run_once(&fixture.host(), &running("0.2.10")));

    assert_eq!(upgrade.state(), State::Checking);
}

#[test]
fn an_install_that_did_not_finish_leaves_the_failure_showing() {
    let http = ScriptedTransport::new()
        .answering(ScriptedReply::new(200).body(b"0.2.11\n"))
        .answering(ScriptedReply::new(500));
    let fixture = Fixture::new(http);
    let upgrade = AutoUpgrade::new();

    futures_executor::block_on(upgrade.run_once(&fixture.host(), &running("0.2.10")));

    assert_eq!(upgrade.state(), State::Failed);
    assert_eq!(upgrade.status_label(), "upgrade failed");
}

#[test]
fn a_check_that_was_stopped_before_it_started_never_reaches_the_release_host() {
    let fixture = Fixture::new(serving_a_release());
    let upgrade = AutoUpgrade::new();
    upgrade.stop();

    futures_executor::block_on(upgrade.run_loop(&fixture.host(), &running("0.2.10")));

    assert_eq!(upgrade.state(), State::Idle);
    assert!(fixture.http.sent().is_empty());
}

#[test]
fn a_loop_that_installed_a_build_stops_rather_than_installing_another() {
    let fixture = Fixture::new(serving_a_release());
    let upgrade = AutoUpgrade::new();

    futures_executor::block_on(upgrade.run_loop(&fixture.host(), &running("0.2.10")));

    assert_eq!(upgrade.state(), State::Ready);
    assert_eq!(fixture.http.remaining(), 0);
    assert_eq!(fixture.http.sent().len(), 3);
}

#[test]
fn a_loop_already_holding_a_ready_build_never_checks_again() {
    let fixture = Fixture::new(serving_a_release());
    let upgrade = AutoUpgrade::new();
    upgrade.set_state(State::Ready);

    futures_executor::block_on(upgrade.run_loop(&fixture.host(), &running("0.2.10")));

    assert!(fixture.http.sent().is_empty());
}
