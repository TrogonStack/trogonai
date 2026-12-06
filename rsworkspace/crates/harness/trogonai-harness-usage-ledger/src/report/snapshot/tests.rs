use super::*;
use crate::report::{ModelUsage, Scope, UsageTokens};
use serde_json::Value;
use trogonai_harness_types::ModelId;
use trogonai_harness_types::generation::GenerationCost;
use trogonai_harness_types::time::UnixMillis;

fn model(raw: &str) -> ModelId {
    ModelId::new(raw).expect("a non-empty model slug")
}

fn cost(amount: f64) -> GenerationCost {
    GenerationCost::new(amount).expect("a finite, non-negative amount")
}

fn totals(requests: Option<u64>, reasoning: Option<u64>) -> Totals {
    Totals {
        tokens: UsageTokens::new(10, 2, 3, 1, reasoning).expect("totals that hold together"),
        requests,
        cost: cost(0.25),
    }
}

fn report() -> Snapshot {
    Snapshot {
        scope: Scope::Days7,
        snapshot_time: UnixMillis::new(200),
        window_start: UnixMillis::new(100),
        coverage_started_at: Some(UnixMillis::new(150)),
        coverage: Coverage::Partial,
        completeness: Completeness::Complete,
        totals: Some(totals(Some(1), None)),
        models: vec![ModelUsage {
            model: model("rust/provider-model"),
            totals: totals(Some(1), None),
        }],
        session_activity: None,
    }
}

fn parsed(json: &str) -> Value {
    serde_json::from_str(json).expect("the snapshot renders a JSON document")
}

#[test]
fn the_lines_and_the_document_agree_about_the_same_window() {
    let report = report();
    let text = UsageSnapshot::new(&report).render(OutputFormat::Text);
    assert!(text.contains("Total tokens  12"));
    assert!(text.contains("rust/provider-model"));

    let json = parsed(&UsageSnapshot::new(&report).render(OutputFormat::Json));
    assert_eq!(json["period"], "7d");
    assert_eq!(json["totals"]["total_tokens"], 12);
    assert_eq!(json["models"][0]["model"], "rust/provider-model");
}

#[test]
fn a_count_nothing_reported_is_left_out_of_the_lines_and_said_out_loud_in_the_document() {
    let report = report();
    let text = UsageSnapshot::new(&report).render_text();
    assert!(
        !text.contains("Reasoning"),
        "a row for a count nobody reported would read as a count of zero"
    );

    let json = parsed(&UsageSnapshot::new(&report).render_json());
    assert!(json["totals"]["reasoning_tokens"].is_null());
}

#[test]
fn a_count_that_was_reported_gets_its_own_row() {
    let mut report = report();
    report.totals = Some(totals(Some(4), Some(2)));
    let text = UsageSnapshot::new(&report).render_text();
    assert!(text.contains("Reasoning     2\n"));
    assert!(text.contains("Requests      4\n"));
}

#[test]
fn a_window_trogonai_joined_partway_through_says_when_it_joined() {
    let report = report();
    let text = UsageSnapshot::new(&report).render_text();
    assert!(text.contains("Tracking since Jan 1, 1970 (partial window).\n"));

    let json = parsed(&UsageSnapshot::new(&report).render_json());
    assert_eq!(json["coverage"]["status"], "partial");
    assert_eq!(json["coverage"]["started_at_ms"], 150);
    assert_eq!(json["coverage"]["full_window"], false);
}

#[test]
fn a_window_trogonai_watched_the_whole_of_says_nothing_extra() {
    let mut report = report();
    report.coverage = Coverage::Full;
    let text = UsageSnapshot::new(&report).render_text();
    assert!(!text.contains("Tracking"));

    let json = parsed(&UsageSnapshot::new(&report).render_json());
    assert_eq!(json["coverage"]["full_window"], true);
}

#[test]
fn a_window_trogonai_was_never_watching_has_nothing_to_total() {
    let mut report = report();
    report.coverage = Coverage::NotStarted;
    report.coverage_started_at = None;
    report.totals = None;
    report.models = Vec::new();

    let text = UsageSnapshot::new(&report).render_text();
    assert_eq!(text, "Usage (7 days)\nTracking has not started.\n");

    let json = parsed(&UsageSnapshot::new(&report).render_json());
    assert!(json["totals"].is_null());
    assert!(json["coverage"]["started_at_ms"].is_null());
    assert_eq!(json["models"].as_array().expect("an array").len(), 0);
}

#[test]
fn every_way_a_total_falls_short_is_said_before_the_numbers() {
    for (completeness, caveat) in [
        (
            Completeness::Pending,
            "Known totals exclude pending Gateway reconciliation.\n",
        ),
        (Completeness::Incomplete, "Known totals may be incomplete.\n"),
        (Completeness::Legacy, "This session predates complete usage tracking.\n"),
    ] {
        let mut report = report();
        report.completeness = completeness;
        let text = UsageSnapshot::new(&report).render_text();
        assert!(text.contains(caveat), "{completeness:?} says nothing");
        assert!(
            text.find(caveat).expect("the caveat is there") < text.find("Total tokens").expect("the numbers are there"),
            "a caveat under the numbers is a caveat nobody reads"
        );
        let json = parsed(&UsageSnapshot::new(&report).render_json());
        assert_eq!(json["completeness"], completeness_status(completeness));
    }
}

#[test]
fn a_model_slug_carrying_an_escape_cannot_reach_the_terminal_as_one() {
    let mut report = report();
    report.models = vec![ModelUsage {
        model: model("provider/\u{1b}[31mred"),
        totals: totals(None, None),
    }];

    let text = UsageSnapshot::new(&report).render_text();
    assert!(!text.contains('\u{1b}'));
    assert!(text.contains("\\x1b[31mred"));
}

#[test]
fn a_spend_is_printed_to_the_cent_it_was_charged_at() {
    let mut report = report();
    report.totals = Some(Totals {
        tokens: UsageTokens::ZERO,
        requests: None,
        cost: cost(1.5),
    });
    let text = UsageSnapshot::new(&report).render_text();
    assert!(text.contains("Spend         $1.5000\n"));

    let json = UsageSnapshot::new(&report).render_json();
    assert!(
        json.contains(r#""spend":1.5}"#),
        "a spend is a number, not a rounded string: {json}"
    );
}

#[test]
fn the_scope_titles_the_lines_and_names_the_period() {
    for (scope, title, period) in [
        (Scope::Session, "Session", Value::from("session")),
        (Scope::Hours24, "24 hours", Value::from("24h")),
        (Scope::Days30, "30 days", Value::from("30d")),
    ] {
        let mut report = report();
        report.scope = scope;
        let text = UsageSnapshot::new(&report).render_text();
        assert!(text.starts_with(&format!("Usage ({title})\n")));
        let json = parsed(&UsageSnapshot::new(&report).render_json());
        assert_eq!(json["period"], period);
    }
}
