use super::*;

const NOW: UnixMillis = UnixMillis::new(1_791_752_000_000);

#[test]
fn a_business_plan_without_limit_windows_and_with_unlimited_credits() {
    // The live response for a ChatGPT business plan, trimmed of account ids.
    let body = br#"{"plan_type":"business","rate_limit":null,"code_review_rate_limit":null,
 "additional_rate_limits":null,
 "model_usage":{"gpt-6-astra":{"available":true,"available_at":null,"credits_would_enable":false}},
 "credits":{"has_credits":true,"unlimited":true,"overage_limit_reached":false,"balance":null,
  "approx_local_messages":null,"approx_cloud_messages":null},
 "spend_control":{"reached":false,"individual_limit":null},
 "rate_limit_reached_type":null,"promo":null,
 "rate_limit_reset_credits":{"available_count":0,"applicable_available_count":0}}"#;
    let u = parse(body, NOW).unwrap();
    assert_eq!(u.plan, "business");
    assert_eq!(u.limits.len(), 0);
    assert!(!u.has_windows());
    assert!(u.credits.as_ref().unwrap().unlimited && u.credits.as_ref().unwrap().has_credits);
    assert!(u.credits.as_ref().unwrap().balance.is_none());
    assert!(!u.spend_limit_reached);
}

#[test]
fn a_plan_with_5_hour_and_weekly_windows_code_review_and_an_extra_limit() {
    let body = br#"{"plan_type":"pro",
 "rate_limit":{"allowed":true,"limit_reached":false,
  "primary_window":{"used_percent":42,"limit_window_seconds":18000,"reset_after_seconds":7980,"reset_at":1791759980},
  "secondary_window":{"used_percent":18.5,"limit_window_seconds":604800,"reset_after_seconds":300000,"reset_at":null}},
 "code_review_rate_limit":{"allowed":true,"limit_reached":true,
  "primary_window":{"used_percent":100,"limit_window_seconds":604800,"reset_after_seconds":60,"reset_at":1791752060},
  "secondary_window":null},
 "additional_rate_limits":[{"limit_name":"cloud tasks","metered_feature":"cloud","rate_limit":{"allowed":true,"limit_reached":false,
  "primary_window":{"used_percent":3,"limit_window_seconds":86400,"reset_after_seconds":100,"reset_at":1791752100}}}],
 "credits":{"has_credits":true,"unlimited":false,"balance":"12.40"},
 "spend_control":{"reached":true,"individual_limit":null}}"#;
    let u = parse(body, NOW).unwrap();
    assert_eq!(u.limits.len(), 3);
    assert_eq!(u.limits[0].name, "codex");
    assert_eq!(u.limits[0].primary.as_ref().unwrap().used_percent, 42.0);
    assert_eq!(u.limits[0].primary.as_ref().unwrap().window_seconds, 18000);
    assert_eq!(
        u.limits[0].primary.as_ref().unwrap().resets_at_ms,
        Some(1_791_759_980_000)
    );
    // No reset_at: computed from reset_after_seconds.
    assert_eq!(
        u.limits[0].secondary.as_ref().unwrap().resets_at_ms,
        Some(NOW.as_millis() + 300_000_000)
    );
    assert_eq!(u.limits[1].name, "code review");
    assert!(u.limits[1].reached);
    assert_eq!(u.limits[2].name, "cloud tasks");
    assert_eq!(u.credits.as_ref().unwrap().balance.as_deref(), Some("12.40"));
    assert!(u.spend_limit_reached && u.has_windows());

    // A deep copy survives the original.
    let copy = u.clone();
    assert_eq!(copy.limits[2].name, "cloud tasks");
}

#[test]
fn the_profile_gives_lifetime_stats_and_daily_tokens() {
    // The live shape for a business account, trimmed.
    let body = br#"{"profile":{"username":"samdoe12345","display_name":"samdoe","profile_picture_url":"https://x"},
 "stats":{"lifetime_tokens":315686778511,"peak_daily_tokens":11594630891,"current_streak_days":132,
  "longest_streak_days":132,"total_threads":11374,"longest_running_turn_sec":110473,
  "fast_mode_usage_percentage":66.54220886817048,"total_skills_used":81157,"unique_skills_used":178,
  "most_used_reasoning_effort":"xhigh","most_used_reasoning_effort_percentage":85.06233504754985,
  "daily_usage_buckets":[{"start_date":"2026-10-11","tokens":39877412},{"start_date":"2026-10-10","tokens":52293426},
   {"start_date":"2026-10-01","tokens":1000},{"start_date":"2026-09-30","tokens":7}],
  "cumulative_daily_usage_buckets":[],"weekly_usage_buckets":[],
  "top_invocations":[{"type":"plugin","plugin_id":"superpowers@x","plugin_name":"superpowers","skill_id":null,"skill_name":null,"invocations":11670},
   {"type":"skill","plugin_id":null,"plugin_name":null,"skill_id":"bd04","skill_name":"trogonai-conventions","invocations":11395},
   {"type":"agent","invocations":5}],
  "workspace_rank":null,"workspace_total_user_count":null},
 "metadata":{"stats_as_of":"2026-10-11","generated_at":"2026-10-11T21:37:36Z","stats_error":null}}"#;
    let p = parse_profile(body).unwrap();
    assert_eq!(p.name.as_deref(), Some("samdoe"));
    assert_eq!(p.lifetime_tokens, Some(315_686_778_511));
    assert_eq!(p.longest_turn_seconds, Some(110_473));
    assert_eq!(p.chats, Some(11_374));
    assert_eq!(p.reasoning.as_deref(), Some("xhigh"));
    assert_eq!(p.as_of_day, Some(UtcDay::new(20737)));
    // Sorted oldest first, whatever order ChatGPT sends.
    assert_eq!(p.days[0].day, UtcDay::new(20726));
    let today = UtcDay::new(20737);
    assert_eq!(p.tokens_between(today, today), Some(39_877_412));
    assert_eq!(p.tokens_between(today.plus(-6), today), Some(39_877_412 + 52_293_426));
    assert_eq!(
        p.tokens_between(UtcDay::new(20727), today),
        Some(39_877_412 + 52_293_426 + 1000)
    );
    // A day past ChatGPT's stats is unknown, not zero.
    assert_eq!(p.tokens_between(today.plus(1), today.plus(1)), None);

    let copy = p.clone();
    assert_eq!(copy.name.as_deref(), Some("samdoe"));
    assert_eq!(crate::day::parse_date("2000-02-29"), Some(UtcDay::new(11016)));
}

#[test]
fn a_profile_keeps_only_the_most_recent_daily_buckets() {
    let mut body = String::from(r#"{"stats":{"daily_usage_buckets":["#);
    for i in 0..200i64 {
        if i > 0 {
            body.push(',');
        }
        let day = UtcDay::new(20560 + i);
        body.push_str(&format!(r#"{{"start_date":"{day}","tokens":1}}"#));
    }
    body.push_str("]}}");
    let p = parse_profile(body.as_bytes()).unwrap();
    assert_eq!(p.days.len(), MAX_DAYS);
    assert_eq!(p.days[MAX_DAYS - 1].day, UtcDay::new(20560 + 199));
    assert_eq!(p.days[0].day, UtcDay::new(20560 + 199 - MAX_DAYS as i64 + 1));
}

#[test]
fn a_malformed_profile_is_rejected() {
    let bad: [&[u8]; 7] = [
        b"not json",
        b"{}",
        br#"{"stats":[]}"#,
        br#"{"stats":{"lifetime_tokens":-1}}"#,
        br#"{"stats":{"lifetime_tokens":"many"}}"#,
        br#"{"stats":{"fast_mode_usage_percentage":140}}"#,
        br#"{"stats":{"daily_usage_buckets":[{"start_date":"Oct 11","tokens":1}]}}"#,
    ];
    for body in bad {
        assert_eq!(parse_profile(body), Err(ParseError));
    }
}

#[test]
fn the_breakdown_gives_each_models_and_surfaces_share_of_a_period() {
    // The live shape, trimmed: ChatGPT sends every surface, most of them 0.
    let body = br#"{"data":[
 {"date":"2026-10-11","product_surface_usage_values":{"cli":7.0,"desktop_app":10.0,"vscode":0.0,"work_web":1.0,"web":2.0},
  "models":[{"model":"gpt-6.1-sol","speed":"fast","credits":10.0},{"model":"gpt-6.1-sol","speed":"standard","credits":7.0},
   {"model":"gpt-6-astra","speed":"fast","credits":0.0},{"model":"gpt-6-luna","speed":"standard","credits":3.0}]},
 {"date":"2026-10-10","product_surface_usage_values":{"cli":20.0},
  "models":[{"model":"gpt-6-astra","speed":"fast","credits":20.0}]}],
 "units":"percent","group_by":"day"}"#;
    let b = parse_breakdown(body).unwrap();
    // Oldest first; zero entries are dropped.
    assert_eq!(b.days[0].day, UtcDay::new(20736));
    assert_eq!(b.days[1].models.len(), 3);
    assert_eq!(b.days[1].surfaces.len(), 4);

    let today = UtcDay::new(20737);
    let shares = b.model_shares(today, today);
    assert_eq!(shares.len(), 3);
    assert_eq!(shares[0].name, "gpt-6.1-sol");
    assert_eq!(shares[0].speed, "fast");
    assert!((shares[0].percent - 50.0).abs() < 1e-9);
    assert!((shares[1].percent - 35.0).abs() < 1e-9);
    assert!((shares[2].percent - 15.0).abs() < 1e-9);

    let both = b.model_shares(UtcDay::new(20736), today);
    assert_eq!(both[0].name, "gpt-6-astra");
    assert!((both[0].percent - 50.0).abs() < 1e-9);
    assert!((both[3].percent - 7.5).abs() < 1e-9);
    assert_eq!(b.model_shares(UtcDay::new(20738), UtcDay::new(20740)).len(), 0);

    // Surfaces get readable names, and work and personal web add up.
    let surfaces = b.surface_shares(today, today);
    assert_eq!(surfaces.len(), 3);
    assert_eq!(surfaces[0].name, "desktop app");
    assert_eq!(surfaces[1].name, "cli");
    assert_eq!(surfaces[2].name, "web");
    assert!((surfaces[2].percent - 15.0).abs() < 1e-9);

    assert_eq!(
        breakdown_path(UtcDay::new(20727)).as_str(),
        "/backend-api/wham/usage/daily-token-usage-breakdown?start_date=2026-10-01"
    );

    let copy = b.clone();
    assert_eq!(copy.days[1].models[2].model, "gpt-6-luna");
}

#[test]
fn a_malformed_breakdown_is_rejected() {
    let bad: [&[u8]; 7] = [
        b"not json",
        b"{}",
        br#"{"data":{}}"#,
        br#"{"data":[{"date":"Oct 11"}]}"#,
        br#"{"data":[{"date":"2026-10-11","models":{}}]}"#,
        br#"{"data":[{"date":"2026-10-11","models":[{"model":"m","credits":-1}]}]}"#,
        br#"{"data":[{"date":"2026-10-11","product_surface_usage_values":[]}]}"#,
    ];
    for body in bad {
        assert_eq!(parse_breakdown(body), Err(ParseError));
    }
}

#[test]
fn malformed_usage_is_rejected_instead_of_shown() {
    let bad: [&[u8]; 9] = [
        b"not json",
        b"[]",
        b"{}",
        br#"{"plan_type":""}"#,
        br#"{"plan_type":7}"#,
        br#"{"plan_type":"plus","rate_limit":[]}"#,
        br#"{"plan_type":"plus","rate_limit":{"primary_window":{"used_percent":-1,"limit_window_seconds":1}}}"#,
        br#"{"plan_type":"plus","rate_limit":{"primary_window":{"limit_window_seconds":1}}}"#,
        br#"{"plan_type":"plus","credits":{"has_credits":"yes"}}"#,
    ];
    for body in bad {
        assert_eq!(parse(body, NOW), Err(ParseError));
    }
}
