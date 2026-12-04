use super::*;

const T0: i64 = 1_000_000;
const HOUR: i64 = 3_600_000;

fn at(ms: i64) -> UnixMillis {
    UnixMillis::new(ms)
}

fn started(ms: i64) -> FetchState {
    FetchState {
        last_start: Some(at(ms)),
        ..FetchState::default()
    }
}

fn failed(ms: i64) -> FetchState {
    FetchState {
        failed_at: Some(at(ms)),
        ..FetchState::default()
    }
}

#[test]
fn opening_fetches_unless_the_floor_or_a_recent_failure_holds_it() {
    assert!(due(Trigger::Open, true, FetchState::default(), at(T0)));
    assert!(!due(Trigger::Open, true, started(T0), at(T0 + FLOOR_MS - 1)));
    assert!(due(Trigger::Open, true, started(T0), at(T0 + FLOOR_MS)));
    assert!(!due(Trigger::Open, true, failed(T0), at(T0 + 1)));
    let in_flight = FetchState {
        in_flight: true,
        ..FetchState::default()
    };
    assert!(!due(Trigger::Open, true, in_flight, at(T0)));
}

#[test]
fn a_manual_refresh_needs_the_dashboard_open_and_nothing_in_flight_never_the_floor() {
    assert!(!due(Trigger::Manual, false, FetchState::default(), at(T0)));
    assert!(due(Trigger::Manual, true, FetchState::default(), at(T0)));
    assert!(due(Trigger::Manual, true, started(T0), at(T0 + 1)));
    assert!(due(Trigger::Manual, true, failed(T0), at(T0 + 1)));
    let in_flight = FetchState {
        in_flight: true,
        ..FetchState::default()
    };
    assert!(!due(Trigger::Manual, true, in_flight, at(T0)));
}

#[test]
fn a_clock_corrected_backward_does_not_hold_fetches_until_it_catches_up() {
    let back = T0 - HOUR;
    assert!(due(Trigger::Open, false, started(T0), at(back)));
    assert!(due(Trigger::Manual, true, failed(T0), at(back)));
    assert!(due(Trigger::Timer, true, started(T0), at(back)));
    assert!(!due(Trigger::Open, false, started(back), at(back + 1)));
}

#[test]
fn the_timer_fires_every_15_minutes_while_open_never_while_closed() {
    assert!(!due(Trigger::Timer, true, FetchState::default(), at(T0)));
    assert!(!due(Trigger::Timer, true, started(T0), at(T0 + TIMER_MS - 1)));
    assert!(due(Trigger::Timer, true, started(T0), at(T0 + TIMER_MS)));
    assert!(!due(Trigger::Timer, false, started(T0), at(T0 + TIMER_MS)));
}

#[test]
fn finished_days_are_read_once_per_utc_day() {
    let now = at(1_791_676_800_000 + 3 * HOUR);
    let today = UtcDay::of(now);
    let first = Plan::new(Scope::Member, None, now);
    assert!(first.finished && first.budget);
    assert_eq!(
        first.week_range(),
        DayRange {
            first: today.plus(-6),
            last: today.plus(-1)
        }
    );
    assert_eq!(
        first.month_range(),
        Some(DayRange {
            first: today.plus(-10),
            last: today.plus(-1)
        })
    );
    let ten_days_back = at(now.as_millis() - 10 * crate::day::MS_PER_DAY);
    assert_eq!(Plan::new(Scope::Member, None, ten_days_back).month_range(), None);
    assert!(!Plan::new(Scope::Member, Some(today), now).finished);
    assert!(Plan::new(Scope::ApiKey, Some(today.plus(-1)), now).finished);
    assert!(!Plan::new(Scope::ApiKey, Some(today), now).budget);
    let codex = Plan::new(Scope::Codex, None, now);
    assert!(!codex.finished && !codex.budget);
    let grok = Plan::new(Scope::Grok, None, now);
    assert!(!grok.finished && !grok.budget);
}
