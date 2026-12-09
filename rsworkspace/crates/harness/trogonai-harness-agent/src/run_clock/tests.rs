use std::time::Duration;

use super::{RunClock, RunPhase};

const HOUR: Duration = Duration::from_secs(60 * 60);

fn minute(count: u64) -> Duration {
    Duration::from_secs(count * 60)
}

#[test]
fn early_in_the_run_the_model_is_told_how_long_it_has() {
    let said = RunClock::new(Duration::ZERO, HOUR).guidance(Duration::ZERO);
    assert!(said.contains("in about 60 minutes"), "{said}");
    assert!(!said.contains("Do not start new changes"), "{said}");
}

#[test]
fn in_the_last_quarter_it_is_told_to_stop_starting_changes() {
    let clock = RunClock::new(Duration::ZERO, HOUR);
    assert_eq!(clock.phase(minute(44)), RunPhase::Halfway);
    let said = clock.guidance(minute(46));
    assert_eq!(clock.phase(minute(46)), RunPhase::WindingDown);
    assert!(said.contains("Time left in this run: about 14 minutes."), "{said}");
    assert!(said.contains("Do not start new changes"), "{said}");
}

#[test]
fn the_time_left_is_counted_from_when_the_run_started() {
    let clock = RunClock::new(Duration::from_secs(90), HOUR);
    let said = clock.guidance(Duration::from_secs(90) + minute(30));
    assert!(said.contains("about 30 minutes"), "{said}");
}

#[test]
fn the_last_minutes_are_said_the_way_a_person_says_them() {
    let clock = RunClock::new(Duration::ZERO, HOUR);
    assert!(
        clock
            .guidance(minute(59) + Duration::from_secs(1))
            .contains("Time left in this run: about a minute.")
    );
    assert!(
        clock
            .guidance(HOUR)
            .contains("Time left in this run: less than a minute.")
    );
    assert!(
        clock
            .guidance(HOUR * 2)
            .contains("Time left in this run: less than a minute.")
    );
}

#[test]
fn the_model_is_told_once_per_phase_until_the_wind_down_then_on_every_step() {
    let clock = RunClock::new(Duration::ZERO, HOUR);
    let mut told = None;
    let notes: Vec<u64> = (0..=60)
        .filter(|&at| clock.step_guidance(&mut told, minute(at)).is_some())
        .collect();
    let mut expected = vec![0, 30];
    expected.extend(45..=60);
    assert_eq!(
        notes, expected,
        "once at the start and halfway, then every step from the wind-down"
    );
}

#[test]
fn after_the_wind_down_is_announced_each_step_gets_a_short_reminder() {
    let clock = RunClock::new(Duration::ZERO, HOUR);
    let mut told = Some(RunPhase::Halfway);
    let first = clock.step_guidance(&mut told, minute(46)).expect("the announcement");
    let later = clock.step_guidance(&mut told, minute(52)).expect("a reminder");
    assert!(first.contains("undo that change"), "{first}");
    assert_eq!(
        later,
        "Time left in this run: about 8 minutes. No new changes: run the full test suite and leave it passing."
    );
}

#[test]
fn the_wind_down_asks_for_the_full_test_suite_and_an_undo_of_what_broke_it() {
    let said = RunClock::new(Duration::ZERO, HOUR).guidance(minute(50));
    assert!(said.contains("Run the project's full test suite"), "{said}");
    assert!(said.contains("undo that change"), "{said}");
}

#[test]
fn only_the_step_that_enters_the_wind_down_counts_as_entering_it() {
    assert!(RunPhase::entered_wind_down(
        Some(RunPhase::Halfway),
        Some(RunPhase::WindingDown)
    ));
    assert!(RunPhase::entered_wind_down(None, Some(RunPhase::WindingDown)));
    assert!(!RunPhase::entered_wind_down(
        Some(RunPhase::WindingDown),
        Some(RunPhase::WindingDown)
    ));
    assert!(!RunPhase::entered_wind_down(
        Some(RunPhase::Ahead),
        Some(RunPhase::Halfway)
    ));
}

#[test]
fn a_subagent_is_due_when_its_parent_starts_winding_down() {
    let parent = RunClock::new(Duration::ZERO, HOUR);
    let child = parent.for_subagent();
    assert_eq!(parent.phase(minute(45)), RunPhase::WindingDown);
    let said = child.guidance(minute(20));
    assert!(said.contains("needs your report in about 25 minutes"), "{said}");
    assert_eq!(child.phase(minute(33)), RunPhase::Halfway);
    assert_eq!(child.phase(minute(34)), RunPhase::WindingDown);
    assert!(
        child
            .guidance(minute(50))
            .contains("Your report is due in less than a minute.")
    );
}

#[test]
fn a_subagent_is_reminded_to_report_not_to_run_the_suite() {
    let child = RunClock::new(Duration::ZERO, HOUR).for_subagent();
    let mut told = Some(RunPhase::WindingDown);
    let later = child.step_guidance(&mut told, minute(40)).expect("a reminder");
    assert_eq!(
        later,
        "Your report is due in about 5 minutes. No new changes: check what you have and report it."
    );
}

#[test]
fn only_a_subagent_has_a_report_fall_due() {
    let parent = RunClock::new(Duration::ZERO, HOUR);
    let child = parent.for_subagent();
    assert!(!child.report_due(minute(44)));
    assert!(child.report_due(minute(45)));
    assert!(
        !parent.report_due(HOUR * 2),
        "a run's own limit is enforced by cancelling it"
    );
}
