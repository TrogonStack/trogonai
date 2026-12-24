use trogonai_harness_types::time::UnixMillis;

use super::*;

fn oct_11() -> UtcDay {
    UtcDay::of(UnixMillis::new(1_791_676_800_000))
}

#[test]
fn paths_pick_the_filter_for_how_trogonai_is_signed_in() {
    let day = oct_11();
    assert_eq!(
        report_path(Scope::Member, day.plus(-6), day.plus(-1)).unwrap().as_str(),
        "/v1/report?start_date=2026-10-05&end_date=2026-10-10&group_by=model&metered_scope=user"
    );
    assert_eq!(
        report_path(Scope::ApiKey, day, day).unwrap().as_str(),
        "/v1/report?start_date=2026-10-11&end_date=2026-10-11&group_by=model&api_key_id=self"
    );
    assert_eq!(
        budget_path("r-team", day).as_str(),
        "/ai-gateway/usage-report?teamId=r-team&scope=user&start=2026-10-11&end=2026-10-11"
    );
    assert_eq!(report_path(Scope::Codex, day, day), None);
}

#[test]
fn model_rows_parse_merge_duplicates_and_sort_by_cost() {
    let body = br#"{"results":[
 {"model":"openai/gpt-5.6-luna","request_count":1484,"input_tokens":10,"output_tokens":20,
  "cached_input_tokens":3,"cache_creation_input_tokens":4,"reasoning_tokens":5,"total_cost":1.65,
  "market_cost":1.65,"cache_hit_pct":12.5,"p90_ttft_ms":null},
 {"model":"anthropic/claude-opus-5.5","request_count":2168,"total_cost":397.44},
 {"model":"openai/gpt-5.6-luna","request_count":1,"total_cost":0.35}
]}"#;
    let rows = parse_model_rows(body).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].model, "anthropic/claude-opus-5.5");
    let luna = rows[1].totals;
    assert_eq!(luna.request_count, 1485);
    assert!((luna.total_cost - 2.0).abs() < 1e-9);
    assert_eq!(luna.total_tokens(), 37);
    assert_eq!(luna.reasoning_tokens, 5);
    assert!((luna.cache_hit_pct().unwrap() - 12.5 * 1484.0 / 1485.0).abs() < 1e-9);
    assert_eq!(luna.p90_ttft_ms(), None);
}

#[test]
fn perf_percentages_merge_by_request_count_and_p90s_by_request_weight() {
    let body = br#"{"results":[
 {"model":"m","request_count":300,"total_cost":3,"cache_hit_pct":90,"http_failure_pct":1,
  "malformed_response_pct":1,"p90_ttft_ms":2000,"p90_tps":50,"rate_limit_pct":7},
 {"model":"m","request_count":100,"total_cost":1,"cache_hit_pct":50,"http_failure_pct":0,
  "malformed_response_pct":null,"p90_ttft_ms":1000,"p90_tps":70}
]}"#;
    let t = parse_model_rows(body).unwrap()[0].totals;
    assert!((t.cache_hit_pct().unwrap() - 80.0).abs() < 1e-9);
    assert!((t.error_pct().unwrap() - 1.5).abs() < 1e-9);
    assert!((t.p90_ttft_ms().unwrap() - 1750.0).abs() < 1e-9);
    assert!((t.p90_tps().unwrap() - 55.0).abs() < 1e-9);
    assert_eq!(Totals::default().cache_hit_pct(), None);
    assert_eq!(
        parse_model_rows(br#"{"results":[{"model":"m","total_cost":1,"cache_hit_pct":-1}]}"#),
        Err(ParseError)
    );
}

#[test]
fn budgets_reset_on_the_next_day_or_the_next_first() {
    let day = oct_11();
    assert_eq!(RefreshPeriod::Monthly.reset_day(day), Some(day.next_month_start()));
    assert_eq!(RefreshPeriod::Daily.reset_day(day), Some(day.plus(1)));
    assert_eq!(RefreshPeriod::Weekly.reset_day(day), None);
}

#[test]
fn malformed_reports_are_rejected_instead_of_shown() {
    let bad: [&[u8]; 11] = [
        b"not json",
        b"{}",
        br#"{"results":{}}"#,
        br#"{"results":[{"request_count":1,"total_cost":1}]}"#,
        br#"{"results":[{"model":"m","request_count":1}]}"#,
        br#"{"results":[{"model":"m","total_cost":-1}]}"#,
        br#"{"results":[{"model":"m","total_cost":1,"input_tokens":-3}]}"#,
        br#"{"results":[{"model":"","total_cost":1}]}"#,
        br#"{"results":[{"model":"m","request_count":100000000000000000,"total_cost":1,"p90_ttft_ms":1e300}]}"#,
        br#"{"results":[{"model":"m","total_cost":1.7e308},{"model":"m","total_cost":1.7e308}]}"#,
        br#"{"results":[{"model":"m","total_cost":1,"input_tokens":100000000000000000000}]}"#,
    ];
    for body in bad {
        assert_eq!(
            parse_model_rows(body),
            Err(ParseError),
            "{}",
            String::from_utf8_lossy(body)
        );
    }
    assert!(parse_model_rows(br#"{"results":[]}"#).unwrap().is_empty());
    let oversized = vec![b' '; MAX_BODY_BYTES + 1];
    assert_eq!(parse_model_rows(&oversized), Err(ParseError));
}

#[test]
fn the_budget_comes_from_the_members_usage_report_entry() {
    let body = br#"{"scope":"user","users":[{"userId":"usr_1","attribution":"user","keyCount":3,
 "budget":{"limitAmount":31600,"currentSpend":6596.55,"refreshPeriod":"monthly"}}]}"#;
    let budget = parse_budget(body).unwrap().unwrap();
    assert!((budget.limit - 31600.0).abs() < 1e-9);
    assert!((budget.spent - 6596.55).abs() < 1e-9);
    assert_eq!(budget.period, RefreshPeriod::Monthly);
    assert_eq!(parse_budget(br#"{"users":[{"budget":null}]}"#), Ok(None));
    assert_eq!(parse_budget(br#"{"users":[]}"#), Ok(None));
    assert_eq!(
        parse_budget(br#"{"users":[{"budget":{"limitAmount":1,"currentSpend":1,"refreshPeriod":"hourly"}}]}"#),
        Err(ParseError)
    );
}
