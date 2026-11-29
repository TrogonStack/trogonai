use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_usage::cache::{Entry, Finished, Stamped, Today};
use trogonai_harness_usage::codex::{Breakdown, BreakdownDay, ModelValue, Usage};
use trogonai_harness_usage::dashboard::Status;
use trogonai_harness_usage::day::UtcDay;
use trogonai_harness_usage::report::Totals;
use trogonai_harness_usage::view::Views;

use super::*;

const NOW: UnixMillis = UnixMillis::new(20737 * 86_400_000);

fn rows(names: &[&str]) -> Vec<ModelRow> {
    names
        .iter()
        .zip(0_u32..)
        .map(|(name, rank)| ModelRow {
            model: (*name).to_owned(),
            totals: Totals {
                total_cost: f64::from(10 - rank),
                ..Totals::default()
            },
        })
        .collect()
}

fn snapshot(names: &[&str]) -> Snapshot {
    let day = UtcDay::of(NOW);
    let entry = Entry {
        today: Some(Today {
            day,
            at_ms: NOW,
            models: rows(names),
        }),
        finished: Some(Finished {
            day,
            at_ms: NOW,
            days_7: Vec::new(),
            month: Vec::new(),
        }),
        ..Entry::default()
    };
    Snapshot {
        views: Views::build(Some(&entry), NOW),
        status: Status::Ready,
        label: String::new(),
        now: NOW,
        scope: Some(Scope::Member),
        codex: None,
        grok: None,
        local_since: None,
        plan_limits: None,
        plan_failure: None,
    }
}

fn codex_snapshot() -> Snapshot {
    let models = ["a", "b", "c", "d", "e"]
        .into_iter()
        .zip([5.0, 4.0, 3.0, 2.0, 1.0])
        .map(|(model, value)| ModelValue {
            model: model.to_owned(),
            speed: "fast".to_owned(),
            value,
        })
        .collect();
    Snapshot {
        scope: Some(Scope::Codex),
        codex: Some(Stamped {
            at_ms: NOW,
            value: Usage {
                plan: "plus".to_owned(),
                limits: Vec::new(),
                credits: None,
                spend_limit_reached: false,
                profile: None,
                breakdown: Some(Breakdown {
                    days: vec![BreakdownDay {
                        day: UtcDay::of(NOW),
                        models,
                        surfaces: Vec::new(),
                    }],
                }),
            },
        }),
        ..snapshot(&[])
    }
}

#[test]
fn a_refresh_keeps_the_selected_model_by_name() {
    let mut state = State::default();
    state.open(snapshot(&["a", "b", "c"]), 1);
    assert_eq!(state.period, Period::Month);
    assert!(state.set_period(Period::Today));
    assert!(state.move_model(1, 5));
    assert!(state.open_detail());

    state.replace(snapshot(&["c", "b"]), 2);
    assert_eq!(state.selected_model, 1);
    assert!(state.detail);
    assert_eq!(state.generation, 2);

    state.replace(snapshot(&["z"]), 3);
    assert_eq!(state.selected_model, 0);
    assert!(!state.detail);
}

#[test]
fn tab_changes_the_listed_period_only_from_the_table() {
    let mut state = State::default();
    state.open(snapshot(&["a", "b"]), 1);
    assert!(state.set_period(Period::Today));
    assert!(state.move_model(1, 5));
    assert!(state.set_period(Period::Days7));
    assert_eq!(state.selected_model, 0);
    assert!(!state.set_period(Period::Days7));
    assert!(state.set_period(Period::Today));
    assert!(state.open_detail());
    assert!(!state.set_period(Period::Month));
    assert!(state.close_detail());
    assert!(!state.close_detail());

    state.close();
    assert!(!state.set_period(Period::Month));
    state.open(snapshot(&["a"]), 2);
    assert_eq!(state.period, Period::Today);
}

#[test]
fn the_codex_model_list_scrolls_and_keeps_its_place_on_refresh() {
    let mut state = State::default();
    state.open(codex_snapshot(), 1);
    assert!(state.move_model(1, 3));
    assert!(state.move_model(1, 3));
    assert!(!state.move_model(1, 3));
    assert_eq!(state.model_window_start, 2);
    assert_eq!(state.selected_model, 0);

    state.replace(codex_snapshot(), 2);
    assert_eq!(state.model_window_start, 2);
    assert!(state.move_model(-1, 3));
    assert!(state.move_model(-1, 3));
    assert!(!state.move_model(-1, 3));
    assert!(!state.move_model(1, 5));
    assert!(!state.open_detail());
}

#[test]
fn selection_stays_inside_the_visible_model_rows() {
    let mut state = State::default();
    state.open(snapshot(&["a", "b", "c", "d"]), 1);
    assert!(state.set_period(Period::Today));
    assert!(state.move_model(1, 2));
    assert!(state.move_model(1, 2));
    assert_eq!(state.selected_model, 2);
    assert_eq!(state.model_window_start, 1);
    assert_eq!(state.selected_model_name(), Some("c"));

    state.close();
    assert!(!state.active);
    assert!(state.snapshot.is_none());
    assert!(!state.move_model(1, 2));
    assert!(!state.open_detail());
}
