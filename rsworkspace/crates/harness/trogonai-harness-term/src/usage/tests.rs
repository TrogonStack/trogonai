use super::*;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};
use trogonai_harness_usage::day::UtcDay;
use trogonai_harness_usage::report::{ModelRow, Totals};
use trogonai_harness_usage::view::Period;

fn poll_ready<T>(future: impl std::future::Future<Output = T>) -> T {
    futures_util::pin_mut!(future);
    future
        .now_or_never()
        .expect("scripted host-authorized future completes synchronously")
}

#[test]
fn a_pending_refresh_keeps_cached_rows_and_period_navigation_until_cancelled() {
    let now = UtcDay::civil(2026, 10, 30).start();
    let mut usage = Usage::default();
    usage.entry.today = Some(Today {
        day: UtcDay::of(now),
        at_ms: now,
        models: vec![ModelRow {
            model: "rust/fixture1".into(),
            totals: Totals {
                total_cost: 1.25,
                ..Totals::default()
            },
        }],
    });
    usage.menu.open(usage.snapshot(now), 0);
    let cancel = CancelToken::new();
    usage.start_with_cancel(now, cancel.clone(), std::future::pending().boxed_local());
    let mut pending = usage.pending.take().unwrap();
    assert!(pending.as_mut().now_or_never().is_none());
    usage.pending = Some(pending);
    assert_eq!(usage.status, Status::Fetching);
    assert!(usage.menu.set_period(Period::Today));
    assert_eq!(usage.menu.listed_models()[0].model, "rust/fixture1");
    assert!(!usage.start(now, Trigger::Manual));
    assert!(usage.pending.is_some());
    usage.pending.take();
    usage.finish(Err(Failure::Server), now);
    assert_eq!(usage.status, Status::Failed(Failure::Server));
    assert_eq!(usage.menu.listed_models()[0].totals.total_cost, 1.25);
    assert!(!cancel.is_cancelled());

    let in_flight_cancel = CancelToken::new();
    usage.start_with_cancel(now, in_flight_cancel.clone(), std::future::pending().boxed_local());
    usage.close();
    assert!(in_flight_cancel.is_cancelled());
    assert!(usage.pending.is_none());
    assert!(!usage.fetch.in_flight);
    assert_eq!(usage.status, Status::Failed(Failure::Server));
    assert_eq!(usage.entry.today.unwrap().models[0].totals.total_cost, 1.25);
}

#[test]
fn host_authorized_load_accurately_aggregates_tokens_cache_reasoning_and_cost_without_duplicating_today() {
    let now = UtcDay::civil(2026, 10, 30).start();
    let today_body = br#"{
        "results": [
            {
                "model": "anthropic/claude-opus-4",
                "request_count": 2,
                "input_tokens": 100,
                "output_tokens": 50,
                "cached_input_tokens": 80,
                "cache_creation_input_tokens": 20,
                "reasoning_tokens": 15,
                "total_cost": 1.25,
                "cache_hit_pct": 50.0
            }
        ]
    }"#;
    let week_body = br#"{
        "results": [
            {
                "model": "anthropic/claude-opus-4",
                "request_count": 5,
                "input_tokens": 400,
                "output_tokens": 200,
                "cached_input_tokens": 300,
                "cache_creation_input_tokens": 40,
                "reasoning_tokens": 35,
                "total_cost": 3.75,
                "cache_hit_pct": 80.0
            }
        ]
    }"#;
    let month_body = br#"{
        "results": [
            {
                "model": "anthropic/claude-opus-4",
                "request_count": 10,
                "input_tokens": 900,
                "output_tokens": 450,
                "cached_input_tokens": 700,
                "cache_creation_input_tokens": 60,
                "reasoning_tokens": 50,
                "total_cost": 8.75,
                "cache_hit_pct": 70.0
            }
        ]
    }"#;
    let transport = ScriptedTransport::new()
        .answering(ScriptedReply::new(200).body(today_body))
        .answering(ScriptedReply::new(200).body(week_body))
        .answering(ScriptedReply::new(200).body(month_body));
    let timer = FixedTimer::on(FixedClock::new());
    let plan = Plan::new(Scope::ApiKey, None, now);
    let cancel = CancelToken::new();

    let fetched = poll_ready(load_with(plan, now, &transport, &timer, &cancel)).expect("usage report");
    let mut usage = Usage::default();
    usage.menu.open(usage.snapshot(now), 0);
    usage.finish(Ok(fetched), now);

    let snapshot = usage.snapshot(now);
    let today = snapshot.of(Period::Today);
    assert_eq!(today.totals.input_tokens, 100);
    assert_eq!(today.totals.output_tokens, 50);
    assert_eq!(today.totals.cache_read_tokens, 80);
    assert_eq!(today.totals.cache_write_tokens, 20);
    assert_eq!(today.totals.reasoning_tokens, 15);
    assert_eq!(today.totals.total_cost, 1.25);

    let week = snapshot.of(Period::Days7);
    assert_eq!(week.totals.input_tokens, 500);
    assert_eq!(week.totals.output_tokens, 250);
    assert_eq!(week.totals.cache_read_tokens, 380);
    assert_eq!(week.totals.cache_write_tokens, 60);
    assert_eq!(week.totals.reasoning_tokens, 50);
    assert_eq!(week.totals.total_cost, 5.0);

    let month = snapshot.of(Period::Month);
    assert_eq!(month.totals.input_tokens, 1000);
    assert_eq!(month.totals.output_tokens, 500);
    assert_eq!(month.totals.cache_read_tokens, 780);
    assert_eq!(month.totals.cache_write_tokens, 80);
    assert_eq!(month.totals.reasoning_tokens, 65);
    assert_eq!(month.totals.total_cost, 10.0);

    let requests = transport.sent();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[0].url,
        "https://ai-gateway.vercel.sh/v1/report?start_date=2026-10-30&end_date=2026-10-30&group_by=model&api_key_id=self"
    );
    assert_eq!(
        requests[1].url,
        "https://ai-gateway.vercel.sh/v1/report?start_date=2026-10-24&end_date=2026-10-29&group_by=model&api_key_id=self"
    );
    assert_eq!(
        requests[2].url,
        "https://ai-gateway.vercel.sh/v1/report?start_date=2026-10-01&end_date=2026-10-29&group_by=model&api_key_id=self"
    );
    for request in &requests {
        assert!(!request.headers.contains_key("authorization"));
        assert!(!request.headers.contains_key("x-vercel-ai-gateway-team"));
        assert!(!request.headers.contains_key("chatgpt-account-id"));
    }
}

#[test]
fn denied_host_maps_to_refused_and_preserves_failure_across_reopen_within_floor() {
    let now = UtcDay::civil(2026, 10, 30).start();
    let transport = ScriptedTransport::new().refusing(HttpError::Transport {
        message: "http-request-denied".into(),
        possibly_delivered: false,
    });
    let timer = FixedTimer::on(FixedClock::new());
    let plan = Plan::new(Scope::ApiKey, None, now);
    let cancel = CancelToken::new();

    let result = poll_ready(load_with(plan, now, &transport, &timer, &cancel));
    assert_eq!(result, Err(Failure::Refused));

    let mut usage = Usage::default();
    usage.menu.open(usage.snapshot(now), 0);
    usage.finish(result, now);
    assert_eq!(usage.status, Status::Failed(Failure::Refused));

    usage.close();
    let soon = UnixMillis::new(now.as_millis() + 1_000);
    usage.menu.open(usage.snapshot(soon), 1);
    assert!(!usage.start(soon, Trigger::Open));
    assert_eq!(usage.status, Status::Failed(Failure::Refused));
}

#[test]
fn invalid_merged_entry_or_control_bytes_never_corrupt_or_disclose_raw_sequences() {
    let now = UtcDay::civil(2026, 10, 30).start();
    let body = br#"{"results":[{"model":"test/\u001b[31mmodel","request_count":1,"input_tokens":5,"output_tokens":5,"total_cost":0.5}]}"#;
    let transport = ScriptedTransport::new().answering(ScriptedReply::new(200).body(body));
    let timer = FixedTimer::on(FixedClock::new());
    let plan = Plan::new(Scope::ApiKey, Some(UtcDay::of(now)), now);
    let fetched = poll_ready(load_with(plan, now, &transport, &timer, &CancelToken::new())).expect("scrubbed");

    let mut usage = Usage::default();
    usage.menu.open(usage.snapshot(now), 0);
    usage.finish(Ok(fetched), now);
    let snapshot = usage.snapshot(now);
    let model = &snapshot.of(Period::Today).models[0].model;
    assert!(!model.contains('\x1b'), "escape sequence scrubbed: {model:?}");

    let invalid = Entry {
        today: Some(Today {
            day: UtcDay::of(now),
            at_ms: UnixMillis::new(now.as_millis() + 1),
            models: vec![ModelRow {
                model: "bad/model".into(),
                totals: Totals {
                    total_cost: f64::NAN,
                    ..Totals::default()
                },
            }],
        }),
        ..Entry::default()
    };
    usage.finish(Ok(invalid), UnixMillis::new(now.as_millis() + 1));
    assert_eq!(usage.status, Status::Failed(Failure::BadResponse));
    assert_eq!(usage.snapshot(now).of(Period::Today).totals.total_cost, 0.5);
}
