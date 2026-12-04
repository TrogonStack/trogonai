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
fn the_model_is_told_once_per_phase_not_on_every_step() {
    let clock = RunClock::new(Duration::ZERO, HOUR);
    let mut told = None;
    let notes: Vec<u64> = (0..=60)
        .filter(|&at| clock.guidance_on_change(&mut told, minute(at)).is_some())
        .collect();
    assert_eq!(
        notes,
        vec![0, 30, 45],
        "a note at the start, halfway and the wind-down only"
    );
}
