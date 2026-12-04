use super::*;
use crate::cache::{Finished, Stamped, Today};
use crate::day::MS_PER_DAY;
use crate::report::RefreshPeriod;

const HOUR: i64 = 3_600_000;

fn row(model: &str, cost: f64, requests: u64) -> ModelRow {
    ModelRow {
        model: model.to_owned(),
        totals: Totals {
            request_count: requests,
            total_cost: cost,
            ..Totals::default()
        },
    }
}

#[test]
fn seven_days_add_todays_numbers_to_the_finished_days_per_model() {
    let now = UnixMillis::new(20737 * MS_PER_DAY + 5 * HOUR);
    let before = UnixMillis::new(now.as_millis() - 1000);
    let entry = Entry {
        today: Some(Today {
            day: UtcDay::new(20737),
            at_ms: before,
            models: vec![row("a", 1.0, 1), row("b", 4.0, 2)],
        }),
        finished: Some(Finished {
            day: UtcDay::new(20737),
            at_ms: before,
            days_7: vec![row("a", 10.0, 5)],
            month: vec![row("a", 30.0, 9)],
        }),
        budget: Some(Stamped {
            at_ms: now,
            value: Budget {
                limit: 100.0,
                spent: 41.0,
                period: RefreshPeriod::Monthly,
            },
        }),
        ..Entry::default()
    };
    let week = build(Some(&entry), Period::Days7, now);
    assert_eq!(week.models.len(), 2);
    assert_eq!(week.models[0].model, "a");
    assert_eq!(week.models[0].totals.total_cost, 11.0);
    assert_eq!(week.totals.request_count, 8);
    assert!(week.today_current && week.finished_current);
    assert_eq!(week.budget.unwrap().spent, 41.0);

    let day = build(Some(&entry), Period::Today, now);
    assert_eq!(day.totals.total_cost, 5.0);
}

#[test]
fn after_midnight_yesterdays_numbers_are_not_shown_as_today() {
    let yesterday = UnixMillis::new(20736 * MS_PER_DAY + 23 * HOUR);
    let entry = Entry {
        today: Some(Today {
            day: UtcDay::new(20736),
            at_ms: yesterday,
            models: vec![row("a", 9.0, 3)],
        }),
        finished: Some(Finished {
            day: UtcDay::new(20736),
            at_ms: yesterday,
            days_7: vec![row("a", 1.0, 1)],
            month: vec![row("a", 2.0, 1)],
        }),
        ..Entry::default()
    };
    let just_after = UnixMillis::new(20737 * MS_PER_DAY + 1000);
    let today = build(Some(&entry), Period::Today, just_after);
    assert!(!today.today_current);
    assert!(today.models.is_empty());
    assert!(today.is_empty());
    let week = build(Some(&entry), Period::Days7, just_after);
    assert!(!week.finished_current);
    assert_eq!(week.totals.total_cost, 1.0);
}

#[test]
fn periods_cycle_both_ways_and_read_back_from_their_labels() {
    assert_eq!(Period::Today.next(), Period::Days7);
    assert_eq!(Period::Month.next(), Period::Today);
    assert_eq!(Period::Today.previous(), Period::Month);
    for period in Period::ALL {
        assert_eq!(Period::from_label(period.label()), Some(period));
    }
    for gone in ["24h", "30d", "session", ""] {
        assert_eq!(Period::from_label(gone), None);
    }
}
