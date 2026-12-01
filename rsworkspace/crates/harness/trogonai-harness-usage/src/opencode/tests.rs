use super::constants::{DAY_SECONDS, HOUR_SECONDS};
use super::*;

const DOCUMENTED: &str = r#"{
      "usage": {
        "rolling": { "status": "ok", "percent": 30, "resetsAt": "2026-11-21T15:00:00.000Z" },
        "weekly": { "status": "rate-limited", "percent": 100, "resetsAt": "2026-11-23T00:00:00.000Z" },
        "monthly": { "status": "ok", "percent": 50, "resetsAt": "2026-12-01T00:00:00.000Z" }
      }
    }"#;

#[test]
fn the_go_usage_meters_become_three_limit_windows() {
    let limits = parse(DOCUMENTED.as_bytes()).expect("a usage report");
    let names: Vec<&str> = limits.iter().map(|limit| limit.name.as_str()).collect();
    assert_eq!(names, ["5h", "weekly", "monthly"]);
    let rolling = limits[0].primary.as_ref().expect("a window");
    assert!((rolling.used_percent - 30.0).abs() < f64::EPSILON);
    assert_eq!(rolling.window_seconds, 5 * HOUR_SECONDS);
    assert_eq!(
        rolling.resets_at_ms,
        Some(
            GatewayTimestamp::parse("2026-11-21T15:00:00.000Z")
                .expect("a timestamp")
                .as_millis()
        )
    );
    assert_eq!(
        limits[1].primary.as_ref().map(|w| w.window_seconds),
        Some(7 * DAY_SECONDS)
    );
}

#[test]
fn a_rate_limited_meter_is_marked_reached() {
    let limits = parse(DOCUMENTED.as_bytes()).expect("a usage report");
    assert!(!limits[0].reached);
    assert!(limits[1].reached);
    assert!(!limits[2].reached);
}

#[test]
fn a_body_without_usage_meters_is_malformed() {
    for body in [
        "",
        "{}",
        r#"{"usage":{}}"#,
        r#"{"usage":{"rolling":{"status":"ok"}}}"#,
        r#"{"usage":{"rolling":{"percent":3}}}"#,
        r#"{"type":"error","error":{"type":"EntitlementError"}}"#,
    ] {
        assert_eq!(parse(body.as_bytes()), Err(ParseError), "{body:?}");
    }
}

#[test]
fn a_garbled_reset_time_leaves_the_percentage_standing() {
    let body = r#"{"usage":{"rolling":{"status":"ok","percent":12.5,"resetsAt":"soon"}}}"#;
    let limits = parse(body.as_bytes()).expect("a usage report");
    let window = limits[0].primary.as_ref().expect("a window");
    assert!((window.used_percent - 12.5).abs() < f64::EPSILON);
    assert_eq!(window.resets_at_ms, None);
}

const HOUR_MS: i64 = HOUR_SECONDS * 1000;

fn window(name: &str, used_percent: f64, reached: bool, resets_at_ms: Option<i64>) -> Limit {
    Limit {
        name: name.to_owned(),
        reached,
        primary: Some(Window {
            used_percent,
            window_seconds: 5 * HOUR_SECONDS,
            resets_at_ms,
        }),
        secondary: None,
    }
}

fn levels(warnings: &[PlanWarning]) -> Vec<(&str, PlanWarningLevel)> {
    warnings
        .iter()
        .map(|warning| (warning.name.as_str(), warning.level))
        .collect()
}

#[test]
fn a_window_past_eighty_percent_warns_once_per_period() {
    let mut warnings = PlanWarnings::default();
    let limits = [window("weekly", 82.0, false, Some(HOUR_MS))];
    assert_eq!(
        levels(&warnings.new_warnings(&limits)),
        [("weekly", PlanWarningLevel::Approaching)]
    );
    let higher = [window("weekly", 90.0, false, Some(HOUR_MS))];
    assert!(warnings.new_warnings(&higher).is_empty());
}

#[test]
fn a_new_period_re_arms_the_warning() {
    let mut warnings = PlanWarnings::default();
    warnings.new_warnings(&[window("5h", 85.0, false, Some(HOUR_MS))]);
    let next = [window("5h", 85.0, false, Some(6 * HOUR_MS))];
    assert_eq!(
        levels(&warnings.new_warnings(&next)),
        [("5h", PlanWarningLevel::Approaching)]
    );
}

#[test]
fn a_reached_window_warns_as_reached_not_approaching() {
    let mut warnings = PlanWarnings::default();
    let reached = [window("5h", 100.0, true, Some(HOUR_MS))];
    assert_eq!(
        levels(&warnings.new_warnings(&reached)),
        [("5h", PlanWarningLevel::Reached)]
    );
    // The provider can report the same period under the line again, as
    // the meter catches up; it has already been warned about.
    let below = [window("5h", 95.0, false, Some(HOUR_MS))];
    assert!(warnings.new_warnings(&below).is_empty());
}

#[test]
fn an_approaching_window_still_warns_when_it_is_reached() {
    let mut warnings = PlanWarnings::default();
    warnings.new_warnings(&[window("5h", 85.0, false, Some(HOUR_MS))]);
    let reached = [window("5h", 100.0, true, Some(HOUR_MS))];
    assert_eq!(
        levels(&warnings.new_warnings(&reached)),
        [("5h", PlanWarningLevel::Reached)]
    );
}

#[test]
fn a_window_below_the_threshold_never_warns() {
    let mut warnings = PlanWarnings::default();
    let limits = parse(DOCUMENTED.as_bytes()).expect("a usage report");
    // Only the rate-limited weekly meter: 30% and 50% are under the line.
    assert_eq!(
        levels(&warnings.new_warnings(&limits)),
        [("weekly", PlanWarningLevel::Reached)]
    );
    assert!(
        warnings
            .new_warnings(&[window("monthly", 79.9, false, None)])
            .is_empty()
    );
}

#[test]
fn the_warning_names_the_window_and_when_it_resets() {
    let now = 1_000 * HOUR_MS;
    let approaching = PlanWarning {
        name: "weekly".to_owned(),
        level: PlanWarningLevel::Approaching,
        used_percent: 82.4,
        resets_at_ms: Some(now + 52 * HOUR_MS),
    };
    assert_eq!(
        approaching.describe(now),
        "OpenCode Go weekly limit is 82% used; resets in 2d 4h"
    );
    let reached = PlanWarning {
        name: "5h".to_owned(),
        level: PlanWarningLevel::Reached,
        used_percent: 100.0,
        resets_at_ms: Some(now + 72 * 60_000),
    };
    assert_eq!(
        reached.describe(now),
        "OpenCode Go 5h limit reached; turns will be refused until it resets in 1h 12m"
    );
}

#[test]
fn the_status_segment_shows_the_fullest_window_and_its_reset() {
    let now = 1_000 * HOUR_MS;
    let limits = [
        window("5h", 30.0, false, Some(now + 2 * HOUR_MS)),
        window("weekly", 64.0, false, Some(now + 52 * HOUR_MS)),
        window("monthly", 12.0, false, None),
    ];
    assert_eq!(
        status_segment(&limits, now).as_deref(),
        Some("Go weekly 64%, resets in 2d 4h")
    );
}

#[test]
fn a_reached_window_takes_the_status_segment_over_a_fuller_share() {
    let now = 1_000 * HOUR_MS;
    let limits = [
        window("5h", 100.0, true, Some(now + 72 * 60_000)),
        window("monthly", 100.0, false, None),
    ];
    assert_eq!(
        status_segment(&limits, now).as_deref(),
        Some("Go 5h limit reached, resets in 1h 12m")
    );
    assert_eq!(status_segment(&[], now), None);
}

#[test]
fn the_request_carries_the_key_and_never_follows_a_redirect() {
    let usage = PlanUsage::new(
        "https://opencode.ai/inference/go/v1/usage".to_owned(),
        Bearer::new("oc_sk_test").expect("a key"),
    );
    let request = usage.http();
    assert_eq!(request.url, "https://opencode.ai/inference/go/v1/usage");
    assert_eq!(request.headers["authorization"], "Bearer oc_sk_test");
    assert_eq!(request.redirects, trogonai_harness_host::Redirects::Returned);
}
