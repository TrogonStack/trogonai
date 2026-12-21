use super::*;
use trogonai_harness_usage::day::UtcDay;
use trogonai_harness_usage::report::{ModelRow, Totals};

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
    usage.start_with(now, std::future::pending().boxed_local());
    let mut pending = usage.pending.take().unwrap();
    assert!(pending.as_mut().now_or_never().is_none());
    usage.pending = Some(pending);
    assert_eq!(usage.status, Status::Fetching);
    assert!(usage.menu.set_period(trogonai_harness_usage::view::Period::Today));
    assert_eq!(usage.menu.listed_models()[0].model, "rust/fixture1");
    usage.start(now, Trigger::Manual);
    assert!(usage.pending.is_some());
    usage.pending.take();
    usage.finish(Err(Failure::Server), now);
    assert_eq!(usage.status, Status::Failed(Failure::Server));
    assert_eq!(usage.menu.listed_models()[0].totals.total_cost, 1.25);
    usage.close();
    assert!(usage.pending.is_none());
    assert!(!usage.fetch.in_flight);
    assert_eq!(usage.entry.today.unwrap().models[0].totals.total_cost, 1.25);
}
