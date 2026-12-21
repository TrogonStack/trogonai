use super::*;

fn at(value: &str) -> u64 {
    chrono::DateTime::parse_from_rfc3339(value).unwrap().timestamp_millis() as u64
}

fn range() -> UtcDateRange {
    UtcDateRange::parse("2025-12-01", "2025-12-02").unwrap()
}

fn transition(sequence: u64, at_ms: Option<u64>, from: Option<WorkStatus>, to: WorkStatus) -> StatusTransition {
    StatusTransition::new(sequence, at_ms, from, to)
}

fn history(id: &str, number: u64, transitions: Vec<StatusTransition>) -> IssueHistory {
    IssueHistory {
        id: id.into(),
        number,
        title: format!("Issue {number}"),
        transitions,
    }
}

fn started(sequence: u64, at_ms: u64) -> StatusTransition {
    transition(sequence, Some(at_ms), None, WorkStatus::InProgress)
}

fn done(sequence: u64, at_ms: u64, from: WorkStatus) -> StatusTransition {
    transition(sequence, Some(at_ms), Some(from), WorkStatus::Done)
}

#[test]
fn worked_example_uses_known_final_period_durations() {
    let report = calculate(
        range(),
        &[
            history(
                "a",
                1,
                vec![
                    started(1, at("2025-12-01T09:00:00Z")),
                    done(2, at("2025-12-01T13:00:00Z"), WorkStatus::InProgress),
                ],
            ),
            history(
                "b",
                2,
                vec![
                    started(1, at("2025-12-01T10:00:00Z")),
                    done(2, at("2025-12-01T16:00:00Z"), WorkStatus::InProgress),
                ],
            ),
            history(
                "c",
                3,
                vec![
                    transition(1, Some(at("2025-12-01T08:00:00Z")), None, WorkStatus::Backlog),
                    done(2, at("2025-12-01T12:00:00Z"), WorkStatus::Backlog),
                ],
            ),
        ],
    );

    assert_eq!(report.throughput, 3);
    assert_eq!(report.eligible_sample_size, 2);
    assert_eq!(report.median_cycle_time_ms, Some(5 * 60 * 60 * 1000));
    assert_eq!(report.excluded.missing_start, 1);
    let issue = |id: &str| report.issues.iter().find(|issue| issue.id == id).unwrap();
    assert_eq!(issue("a").cycle_time_ms, Some(4 * 60 * 60 * 1000));
    assert_eq!(issue("b").cycle_time_ms, Some(6 * 60 * 60 * 1000));
    assert_eq!(issue("c").cycle_time_ms, None);
}

#[test]
fn range_is_half_open_and_midnight_belongs_to_the_next_day() {
    let at_end = history(
        "next",
        1,
        vec![
            started(1, at("2025-12-01T22:00:00Z")),
            done(2, at("2025-12-02T00:00:00Z"), WorkStatus::InProgress),
        ],
    );
    assert_eq!(calculate(range(), std::slice::from_ref(&at_end)).throughput, 0);
    let next_day = UtcDateRange::parse("2025-12-02", "2025-12-03").unwrap();
    assert_eq!(calculate(next_day, std::slice::from_ref(&at_end)).throughput, 1);

    let at_start = history(
        "start",
        2,
        vec![
            started(1, at("2025-11-30T22:00:00Z")),
            done(2, at("2025-12-01T00:00:00Z"), WorkStatus::InProgress),
        ],
    );
    assert_eq!(calculate(range(), std::slice::from_ref(&at_start)).throughput, 1);
}

#[test]
fn reopened_work_counts_once_using_the_final_work_period() {
    let report = calculate(
        range(),
        &[history(
            "reopened",
            1,
            vec![
                started(1, at("2025-12-01T08:00:00Z")),
                done(2, at("2025-12-01T10:00:00Z"), WorkStatus::InProgress),
                transition(
                    3,
                    Some(at("2025-12-01T11:00:00Z")),
                    Some(WorkStatus::Done),
                    WorkStatus::InProgress,
                ),
                done(4, at("2025-12-01T13:00:00Z"), WorkStatus::InProgress),
            ],
        )],
    );

    assert_eq!(report.throughput, 1);
    assert_eq!(report.issues[0].started_at_ms, Some(at("2025-12-01T11:00:00Z")));
    assert_eq!(report.issues[0].cycle_time_ms, Some(2 * 60 * 60 * 1000));
}

#[test]
fn reopening_to_a_planned_status_waits_for_the_next_started_status() {
    let report = calculate(
        range(),
        &[history(
            "planned",
            1,
            vec![
                started(1, at("2025-12-01T08:00:00Z")),
                done(2, at("2025-12-01T10:00:00Z"), WorkStatus::InProgress),
                transition(
                    3,
                    Some(at("2025-12-01T11:00:00Z")),
                    Some(WorkStatus::Done),
                    WorkStatus::Todo,
                ),
                transition(
                    4,
                    Some(at("2025-12-01T12:00:00Z")),
                    Some(WorkStatus::Todo),
                    WorkStatus::InReview,
                ),
                done(5, at("2025-12-01T13:00:00Z"), WorkStatus::InReview),
            ],
        )],
    );

    assert_eq!(report.throughput, 1);
    assert_eq!(report.issues[0].started_at_ms, Some(at("2025-12-01T12:00:00Z")));
    assert_eq!(report.issues[0].cycle_time_ms, Some(60 * 60 * 1000));
}

#[test]
fn reopening_before_the_range_ends_removes_the_completion_until_it_finishes_again() {
    let reopened = history(
        "open",
        1,
        vec![
            started(1, at("2025-12-01T08:00:00Z")),
            done(2, at("2025-12-01T10:00:00Z"), WorkStatus::InProgress),
            transition(
                3,
                Some(at("2025-12-01T11:00:00Z")),
                Some(WorkStatus::Done),
                WorkStatus::InProgress,
            ),
        ],
    );
    let report = calculate(range(), &[reopened]);
    assert_eq!(report.throughput, 0);
    assert_eq!(report.excluded.reopened, 1);
    assert_eq!(report.excluded_completions[0].id, "open");

    let after_end = history(
        "closed",
        2,
        vec![
            started(1, at("2025-12-01T08:00:00Z")),
            done(2, at("2025-12-01T10:00:00Z"), WorkStatus::InProgress),
            transition(
                3,
                Some(at("2025-12-02T00:00:01Z")),
                Some(WorkStatus::Done),
                WorkStatus::InProgress,
            ),
        ],
    );
    assert_eq!(calculate(range(), &[after_end]).throughput, 1);
}

#[test]
fn terminal_states_other_than_done_are_excluded() {
    let not_planned = history(
        "np",
        1,
        vec![
            started(1, at("2025-12-01T08:00:00Z")),
            done(2, at("2025-12-01T10:00:00Z"), WorkStatus::InProgress),
            transition(
                3,
                Some(at("2025-12-01T11:00:00Z")),
                Some(WorkStatus::Done),
                WorkStatus::NotPlanned,
            ),
        ],
    );
    let duplicate = history(
        "dup",
        2,
        vec![
            started(1, at("2025-12-01T08:00:00Z")),
            done(2, at("2025-12-01T10:00:00Z"), WorkStatus::InProgress),
            transition(
                3,
                Some(at("2025-12-01T11:00:00Z")),
                Some(WorkStatus::Done),
                WorkStatus::Duplicate,
            ),
        ],
    );
    let report = calculate(range(), &[not_planned, duplicate]);
    assert_eq!(report.throughput, 0);
    assert_eq!(report.excluded.not_planned, 1);
    assert_eq!(report.excluded.duplicate, 1);
}

#[test]
fn a_completion_directly_from_another_terminal_state_does_not_reuse_an_old_start() {
    let report = calculate(
        range(),
        &[history(
            "terminal",
            1,
            vec![
                started(1, at("2025-12-01T08:00:00Z")),
                done(2, at("2025-12-01T10:00:00Z"), WorkStatus::InProgress),
                transition(
                    3,
                    Some(at("2025-12-01T11:00:00Z")),
                    Some(WorkStatus::Done),
                    WorkStatus::NotPlanned,
                ),
                done(4, at("2025-12-01T12:00:00Z"), WorkStatus::NotPlanned),
            ],
        )],
    );

    assert_eq!(report.throughput, 1);
    assert_eq!(report.eligible_sample_size, 0);
    assert_eq!(report.excluded.missing_start, 1);
}

#[test]
fn missing_and_inconsistent_timestamps_leave_the_median_sample() {
    let missing_start = history(
        "missing",
        1,
        vec![
            transition(1, Some(at("2025-12-01T08:00:00Z")), None, WorkStatus::Backlog),
            done(2, at("2025-12-01T12:00:00Z"), WorkStatus::Backlog),
        ],
    );
    let missing_timestamp = history(
        "timestamp",
        2,
        vec![
            started(1, at("2025-12-01T09:00:00Z")),
            transition(2, None, Some(WorkStatus::InProgress), WorkStatus::InReview),
            done(3, at("2025-12-01T12:00:00Z"), WorkStatus::InReview),
        ],
    );
    let report = calculate(range(), &[missing_start, missing_timestamp]);
    assert_eq!(report.throughput, 2);
    assert_eq!(report.eligible_sample_size, 0);
    assert_eq!(report.median_cycle_time_ms, None);
    assert_eq!(report.excluded.missing_start, 1);
    assert_eq!(report.excluded.inconsistent_timestamps, 1);
}

#[test]
fn late_and_repeated_events_do_not_change_the_result() {
    let transitions = vec![
        done(2, at("2025-12-01T13:00:00Z"), WorkStatus::InProgress),
        started(1, at("2025-12-01T09:00:00Z")),
        started(1, at("2025-12-01T09:00:00Z")),
    ];
    let report = calculate(range(), &[history("late", 1, transitions)]);
    assert_eq!(report.throughput, 1);
    assert_eq!(report.issues[0].cycle_time_ms, Some(4 * 60 * 60 * 1000));
}

#[test]
fn empty_sample_has_no_median_and_even_samples_use_the_middle_average() {
    let empty = calculate(range(), &[]);
    assert_eq!(empty.throughput, 0);
    assert_eq!(empty.median_cycle_time_ms, None);
    assert_eq!(empty.excluded.total(), 0);
}

#[test]
fn utc_range_validation_rejects_invalid_dates_and_empty_ranges() {
    assert_eq!(
        UtcDateRange::parse("2025-02-29", "2025-03-02"),
        Err(InsightsError::InvalidDate)
    );
    assert_eq!(
        UtcDateRange::parse("2025-12-02", "2025-12-01"),
        Err(InsightsError::InvalidRange)
    );
    assert_eq!(
        UtcDateRange::parse("2025-12-01", "2025-12-01"),
        Err(InsightsError::InvalidRange)
    );
}

#[test]
fn reversed_clock_excludes_only_the_affected_period() {
    let mut steps = vec![
        started(1, at("2025-12-01T10:00:00Z")),
        done(2, at("2025-12-01T09:00:00Z"), WorkStatus::InProgress),
    ];
    let invalid = calculate(range(), &[history("clock", 1, steps.clone())]);
    assert_eq!(invalid.throughput, 1);
    assert_eq!(invalid.excluded.inconsistent_timestamps, 1);
    assert_eq!(invalid.median_cycle_time_ms, None);
    steps[0].at_ms = None;
    steps.extend([
        transition(
            3,
            Some(at("2025-12-01T12:00:00Z")),
            Some(WorkStatus::Done),
            WorkStatus::InReview,
        ),
        done(4, at("2025-12-01T13:00:00Z"), WorkStatus::InReview),
    ]);
    let repaired = calculate(range(), &[history("clock", 1, steps)]);
    assert_eq!(repaired.median_cycle_time_ms, Some(3_600_000));
    assert_eq!(repaired.excluded.total(), 0);
}
