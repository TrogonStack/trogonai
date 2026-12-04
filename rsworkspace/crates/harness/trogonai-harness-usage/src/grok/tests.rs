use super::*;

#[test]
fn the_credits_shape_gives_the_periods_use_its_reset_products_and_money() {
    let body = br#"{"config":{"creditUsagePercent":42.5,
"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","start":"2026-06-01T00:00:00Z","end":"2026-06-08T00:00:00Z"},
"onDemandCap":{"val":5000},"onDemandUsed":{"val":300},"prepaidBalance":{"val":1250},
"isUnifiedBillingUser":true,
"productUsage":[{"product":"PRODUCT_GROK_BUILD","usagePercent":61.2},{"product":"PRODUCT_CHAT"},{"product":"PRODUCT_UNSPECIFIED","usagePercent":1}],
"history":[{"period":{"type":"USAGE_PERIOD_TYPE_WEEKLY","start":"2026-05-25T00:00:00Z","end":"2026-06-01T00:00:00Z"},"onDemandUsed":{"val":120}}]}}"#;
    let usage = parse_billing(body).unwrap();
    assert_eq!(usage.used_percent, Some(42.5));
    assert_eq!(usage.period, Some(PeriodKind::Weekly));
    // 2026-06-08 is day 20612.
    assert_eq!(usage.resets_at_ms, Some(20612 * day::MS_PER_DAY));
    assert_eq!(usage.products.len(), 2);
    assert_eq!(usage.products[0].name, "grok build");
    assert_eq!(usage.products[0].used_percent, 61.2);
    // A product without a percentage used none of the period.
    assert_eq!(usage.products[1].name, "chat");
    assert_eq!(usage.products[1].used_percent, 0.0);
    assert_eq!(usage.prepaid_cents, Some(1250));
    assert_eq!(usage.on_demand_used_cents, Some(300));
    assert_eq!(usage.on_demand_cap_cents, Some(5000));
    assert!(usage.has_billing() && usage.settings.is_none());
}

#[test]
fn the_older_monthly_shape_becomes_a_share_of_the_allowance() {
    let body = br#"{"config":{"monthlyLimit":{"val":2000},"used":{"val":1234},"onDemandCap":{"val":500},
"billingPeriodStart":"2025-04-01T00:00:00Z","billingPeriodEnd":"2025-05-01T00:00:00Z",
"history":[{"billingCycle":{"year":2025,"month":3},"includedUsed":{"val":1800}}]}}"#;
    let usage = parse_billing(body).unwrap();
    assert!((usage.used_percent.unwrap() - 61.7).abs() < 1e-9);
    assert_eq!(usage.period, Some(PeriodKind::Monthly));
    assert_eq!(
        usage.resets_at_ms,
        Some(UtcDay::civil(2025, 5, 1).days() * day::MS_PER_DAY)
    );
    assert_eq!(usage.on_demand_cap_cents, Some(500));
    assert_eq!(usage.prepaid_cents, None);
}

#[test]
fn no_billing_data_proto3_zeros_and_string_amounts_parse() {
    let empty = parse_billing(br#"{"config":null}"#).unwrap();
    assert!(!empty.has_billing());
    let bare = parse_billing(b"{}").unwrap();
    assert!(!bare.has_billing());

    let zeros = parse_billing(br#"{"config":{"prepaidBalance":{},"onDemandCap":{"val":"4299"}}}"#).unwrap();
    assert_eq!(zeros.prepaid_cents, Some(0));
    assert_eq!(zeros.on_demand_cap_cents, Some(4299));
    assert_eq!(zeros.used_percent, None);

    // Bought credits arrive negative; an unused period leaves out its 0%.
    let unused = parse_billing(
            br#"{"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","end":"2026-10-14T05:50:16.561Z"},"prepaidBalance":{"val":-500},"onDemandUsed":{},"onDemandCap":{}}}"#,
        )
        .unwrap();
    assert_eq!(unused.used_percent, Some(0.0));
    assert_eq!(unused.prepaid_cents, Some(500));
    assert_eq!(
        unused.resets_at_ms,
        Some((UtcDay::civil(2026, 10, 14).days() * 86_400 + 5 * 3600 + 50 * 60 + 16) * 1000 + 561)
    );
}

#[test]
fn malformed_billing_is_rejected() {
    let bad: [&[u8]; 9] = [
        b"[]",
        b"not json",
        br#"{"config":[]}"#,
        br#"{"config":{"creditUsagePercent":-1}}"#,
        br#"{"config":{"creditUsagePercent":"42"}}"#,
        br#"{"config":{"prepaidBalance":5}}"#,
        br#"{"config":{"prepaidBalance":{"val":"lots"}}}"#,
        br#"{"config":{"productUsage":{}}}"#,
        br#"{"config":{"productUsage":[{"product":7}]}}"#,
    ];
    for body in bad {
        assert_eq!(
            parse_billing(body),
            Err(ParseError),
            "{}",
            String::from_utf8_lossy(body)
        );
    }
}

#[test]
fn settings_give_the_plans_name_pay_as_you_go_and_a_teams_usage_page() {
    let settings = parse_settings(
            br#"{"subscription_tier":"supergrok_heavy","subscription_tier_display":"SuperGrok Heavy","on_demand_enabled":true,
"usage_billing_redirect_url":"https://console.x.ai/team/usage","leader_mode":false}"#,
        )
        .unwrap();
    assert_eq!(settings.plan.as_deref(), Some("SuperGrok Heavy"));
    assert_eq!(settings.on_demand_enabled, Some(true));
    assert_eq!(settings.usage_url.as_deref(), Some("https://console.x.ai/team/usage"));

    let fallback =
        parse_settings(br#"{"subscription_tier":"supergrok","usage_billing_redirect_url":"javascript:alert(1)"}"#)
            .unwrap();
    assert_eq!(fallback.plan.as_deref(), Some("supergrok"));
    assert_eq!(fallback.usage_url, None);
    assert_eq!(fallback.on_demand_enabled, None);
}

#[test]
fn a_clone_survives_the_original_and_stays_valid() {
    let mut usage = parse_billing(
        br#"{"config":{"creditUsagePercent":5,"productUsage":[{"product":"PRODUCT_GROK_BUILD","usagePercent":5}]}}"#,
    )
    .unwrap();
    usage.settings = Some(Settings {
        plan: Some("SuperGrok".to_string()),
        on_demand_enabled: None,
        usage_url: Some("https://grok.com/usage".to_string()),
    });
    let copy = usage.clone();
    assert_eq!(copy, usage);
    assert!(copy.valid());
    assert_eq!(copy.products[0].name, "grok build");
    assert_eq!(copy.plan(), Some("SuperGrok"));
}

#[test]
fn rfc_3339_times_with_fractions_and_offsets() {
    let base = UtcDay::civil(2026, 6, 8).days() * day::MS_PER_DAY;
    assert_eq!(time_of("2026-06-08T00:00:00Z"), Some(base));
    assert_eq!(time_of("2026-06-08T00:00:01.5Z"), Some(base + 1500));
    assert_eq!(time_of("2026-06-08T00:00:00+02:00"), Some(base - 2 * 3_600_000));
    assert_eq!(time_of("2026-06-08T00:00:00-01:30"), Some(base + 90 * 60_000));
    for bad in [
        "2026-06-08",
        "2026-06-08T00:00:00",
        "2026-13-08T00:00:00Z",
        "2026-06-08T00:00:00.Z",
        "2026-06-08T00:00:00Zx",
    ] {
        assert_eq!(time_of(bad), None, "{bad}");
    }
}
