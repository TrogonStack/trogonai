use super::*;
use crate::day::{MS_PER_DAY, UtcDay};
use serde_json::Value;
use trogonai_harness_types::local_time::{Zone, pin_zone};

const MS_PER_MINUTE: i64 = 60_000;
use crate::cache::{Entry, Finished, Stamped, Today};
use crate::report::{Budget, ModelRow};
use crate::view::Views;

const HOUR: i64 = 3_600_000;
const AT: i64 = 20737 * MS_PER_DAY + 8 * HOUR + 14 * MS_PER_MINUTE;

fn snapshot(entry: Option<&Entry>, status: Status, scope: Option<Scope>, label: &str) -> Snapshot {
    Snapshot {
        views: Views::build(entry, UnixMillis::new(AT)),
        status,
        label: label.to_owned(),
        now: UnixMillis::new(AT),
        scope,
        codex: entry.and_then(|e| e.codex.clone()),
        grok: entry.and_then(|e| e.grok.clone()),
        local_since: None,
        plan_limits: None,
        plan_failure: None,
    }
}

fn parse(json: &str) -> Value {
    serde_json::from_str(json).unwrap()
}

#[test]
fn usage_text_and_json_render_the_same_ai_gateway_facts() {
    let _zone = pin_zone(Zone::utc());
    let at = UnixMillis::new(AT);
    let day = UtcDay::of(at);
    let entry = Entry {
        today: Some(Today {
            day,
            at_ms: at,
            models: vec![ModelRow {
                model: "anthropic/claude-opus-5.5".to_owned(),
                totals: Totals {
                    request_count: 3,
                    input_tokens: 10,
                    output_tokens: 5,
                    total_cost: 1.5,
                    ..Totals::default()
                },
            }],
        }),
        finished: Some(Finished {
            day,
            at_ms: at,
            days_7: Vec::new(),
            month: Vec::new(),
        }),
        budget: Some(Stamped {
            at_ms: at,
            value: Budget {
                limit: 100.0,
                spent: 25.0,
                period: RefreshPeriod::Monthly,
            },
        }),
        ..Entry::default()
    };
    let snap = snapshot(Some(&entry), Status::Failed(Failure::RateLimited), None, "");
    let document = Document::new(&snap, Period::Days7);

    let text = document.text();
    assert!(text.starts_with(
            "Usage (7d, UTC) from AI Gateway, updated 08:14 UTC\nRefresh failed: rate limited, try again shortly.\nBudget        $25.00 of $100.00 this month\n"
        ));
    assert!(text.contains("- anthropic/claude-opus-5.5  $1.5000  3 requests  15 tokens"));

    let root = parse(&document.json());
    assert_eq!(root["kind"], "usage");
    assert_eq!(root["schema_version"], 2);
    assert_eq!(root["period"], "7d");
    assert_eq!(root["status"], "failed");
    assert_eq!(root["reason"], "rate_limited");
    assert_eq!(root["totals"]["request_count"], 3);
    assert_eq!(root["models"][0]["totals"]["total_tokens"], 15);
    assert_eq!(root["budget"]["period"], "monthly");
    assert!(root["codex"].is_null());
    assert_eq!(root["source"], "ai_gateway");
}

#[test]
fn a_plans_limits_print_beside_the_local_record() {
    let limit = |name: &str, used: f64, reached: bool| codex::Limit {
        name: name.to_owned(),
        reached,
        primary: Some(codex::Window {
            used_percent: used,
            window_seconds: 5 * 3600,
            resets_at_ms: Some(AT + HOUR),
        }),
        secondary: None,
    };
    let snap = Snapshot {
        plan_limits: Some(Stamped {
            at_ms: UnixMillis::new(AT),
            value: vec![limit("5h", 30.0, false), limit("weekly", 100.0, true)],
        }),
        ..snapshot(None, Status::Ready, Some(Scope::Local), "opencode-go")
    };
    let document = Document::new(&snap, Period::Today);

    let text = document.text();
    assert!(
        text.contains(
            "Plan limits, updated 08:14 UTC
"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "- 5h: 30% used, resets 09:14 UTC
"
        ),
        "{text}"
    );
    assert!(text.contains("- weekly: 100% used, limit reached, resets"), "{text}");

    let root = parse(&document.json());
    assert_eq!(root["plan_limits"][0]["name"], "5h");
    assert_eq!(root["plan_limits"][1]["reached"], true);
    assert!(root["plan_limits_failure"].is_null());
}

#[test]
fn a_plan_that_could_not_be_read_says_why() {
    let snap = Snapshot {
        plan_failure: Some(Failure::Refused),
        ..snapshot(None, Status::Ready, Some(Scope::Local), "opencode-go")
    };
    let document = Document::new(&snap, Period::Today);

    assert!(
        document
            .text()
            .contains("Plan limits: Refresh failed: the provider's usage endpoint refused this sign-in"),
        "{}",
        document.text()
    );
    assert_eq!(parse(&document.json())["plan_limits_failure"], "refused");
}

#[test]
fn a_local_record_shows_what_its_provider_said_it_charged() {
    let at = UnixMillis::new(AT);
    let entry = Entry {
        today: Some(Today {
            day: UtcDay::of(at),
            at_ms: at,
            models: vec![ModelRow {
                model: "kimi-k3".to_owned(),
                totals: Totals {
                    request_count: 1,
                    input_tokens: 1200,
                    output_tokens: 300,
                    total_cost: 0.00412,
                    ..Totals::default()
                },
            }],
        }),
        ..Entry::default()
    };
    let snap = snapshot(Some(&entry), Status::Ready, Some(Scope::Local), "opencode-go");
    let document = Document::new(&snap, Period::Today);

    let text = document.text();
    assert!(text.contains("Spend is what the provider said it charged."), "{text}");
    assert!(text.contains("Spend         $0.0041\n"), "{text}");
    let root = parse(&document.json());
    assert!((root["totals"]["spend"].as_f64().expect("spend") - 0.00412).abs() < 1e-9);
}

#[test]
fn a_local_record_is_labelled_as_such_and_reports_no_spend() {
    let at = UnixMillis::new(AT);
    let day = UtcDay::of(at);
    let entry = Entry {
        today: Some(Today {
            day,
            at_ms: at,
            models: vec![ModelRow {
                model: "acme/model-1".to_owned(),
                totals: Totals {
                    request_count: 2,
                    input_tokens: 30,
                    output_tokens: 9,
                    reasoning_tokens: 4,
                    ..Totals::default()
                },
            }],
        }),
        ..Entry::default()
    };
    let sign_in = crate::local::LocalSignIn::of(
        trogonai_harness_types::config::CredentialSource::Configured,
        trogonai_harness_types::ProviderId::Gateway,
    )
    .expect("a local sign-in");
    let snap = snapshot(Some(&entry), Status::Ready, Some(Scope::Local), sign_in.label());
    let document = Document::new(&snap, Period::Today);

    let text = document.text();
    assert!(text.starts_with("Usage (today, UTC) recorded locally by trogonai\ngateway via configured provider (recorded locally by trogonai): this provider reports no usage"), "{text}");
    assert!(!text.contains("Recorded since"), "{text}");
    assert!(text.contains("Requests      2\n"), "{text}");
    assert!(text.contains("- acme/model-1  2 requests  39 tokens\n"), "{text}");
    assert!(!text.contains('$'), "{text}");

    let root = parse(&document.json());
    assert_eq!(root["source"], "local");
    assert_eq!(root["status"], "ready");
    assert_eq!(root["totals"]["request_count"], 2);
    assert!(root["totals"]["spend"].is_null());
    assert!(root["models"][0]["totals"]["spend"].is_null());
    assert!(root["recorded_since"].is_null());
}

#[test]
fn a_local_record_that_starts_inside_the_period_says_since_when() {
    let since = UnixMillis::new(AT - 2 * MS_PER_DAY);
    let snap = Snapshot {
        local_since: Some(since),
        plan_limits: None,
        plan_failure: None,
        ..snapshot(None, Status::Ready, Some(Scope::Local), "acme")
    };

    let week = Document::new(&snap, Period::Days7);
    let expected = format!("Recorded since {}; ", UtcDay::of(since));
    assert!(week.text().contains(&expected), "{}", week.text());
    assert_eq!(parse(&week.json())["recorded_since"], UtcDay::of(since).to_string());

    let today = Document::new(&snap, Period::Today);
    assert!(!today.text().contains("Recorded since"), "{}", today.text());
    assert!(parse(&today.json())["recorded_since"].is_null());
}

#[test]
fn a_missing_sign_in_says_what_to_do_in_text_and_json() {
    let snap = snapshot(None, Status::Unavailable(Unavailable::NoGatewaySignIn), None, "");
    let document = Document::new(&snap, Period::Month);
    assert_eq!(
        document.text().lines().nth(1),
        Some("Usage needs an AI Gateway sign-in: run trogonai-agent login or set an API key.")
    );
    let root = parse(&document.json());
    assert_eq!(root["status"], "unavailable");
    assert_eq!(root["reason"], "no_gateway_sign_in");
    assert!(root["fetched_at_ms"].is_null());
}

#[test]
fn usage_text_and_json_render_a_grok_plans_allowance_and_credits() {
    let _zone = pin_zone(Zone::utc());
    let entry = Entry {
        grok: Some(Stamped {
            at_ms: UnixMillis::new(AT),
            value: grok::Usage {
                used_percent: Some(42.7),
                period: Some(grok::PeriodKind::Weekly),
                resets_at_ms: Some(20741 * MS_PER_DAY),
                products: vec![grok::Product {
                    name: "grok build".to_owned(),
                    used_percent: 61.2,
                }],
                prepaid_cents: Some(0),
                on_demand_used_cents: Some(300),
                on_demand_cap_cents: Some(10000),
                settings: Some(grok::Settings {
                    plan: Some("SuperGrok".to_owned()),
                    on_demand_enabled: None,
                    usage_url: None,
                }),
            },
        }),
        ..Entry::default()
    };
    let snap = snapshot(Some(&entry), Status::Ready, Some(Scope::Grok), "grok (xAI)");
    assert_eq!(
        Document::new(&snap, Period::Month).text(),
        concat!(
            "Grok usage from xAI, updated 08:14 UTC\n",
            "Plan          SuperGrok\n",
            "Used          42% of the weekly allowance, resets Oct 15, 2026 00:00 UTC\n",
            "By product    grok build 61.2%\n",
            "Credits       none\n",
            "Pay as you go $3.00 of $100.00 this month\n",
        )
    );

    let failed = Snapshot {
        status: Status::Failed(Failure::Network),
        ..snap.clone()
    };
    assert!(
        Document::new(&failed, Period::Month)
            .text()
            .contains("Refresh failed: couldn't reach Grok.\n")
    );

    let root = parse(&Document::new(&snap, Period::Month).json());
    assert_eq!(root["source"], "grok");
    assert!(root["codex"].is_null());
    assert_eq!(root["grok"]["used_percent"], 42.7);
    assert_eq!(root["grok"]["period"], "weekly");
    assert_eq!(root["grok"]["settings"]["plan"], "SuperGrok");
}

fn grok_usage_text_in(rule: &str) -> String {
    let _zone = pin_zone(Zone::posix(rule).expect("a valid POSIX rule"));
    let entry = Entry {
        grok: Some(Stamped {
            at_ms: UnixMillis::new(AT),
            value: grok::Usage {
                used_percent: Some(42.7),
                period: Some(grok::PeriodKind::Weekly),
                resets_at_ms: Some(20741 * MS_PER_DAY + 2 * HOUR),
                products: Vec::new(),
                prepaid_cents: None,
                on_demand_used_cents: None,
                on_demand_cap_cents: None,
                settings: None,
            },
        }),
        ..Entry::default()
    };
    let snap = snapshot(Some(&entry), Status::Ready, Some(Scope::Grok), "grok (xAI)");
    Document::new(&snap, Period::Month).text()
}

#[test]
fn grok_clocks_and_reset_date_come_from_the_same_local_reading() {
    let text = grok_usage_text_in("EST5");
    assert!(text.starts_with("Grok usage from xAI, updated 03:14 EST\n"), "{text}");
    assert!(
        text.contains("resets Oct 14, 2026 21:00 EST\n"),
        "a zone west of UTC moves the reset to the previous day: {text}"
    );
}

#[test]
fn usage_clocks_name_a_zone_east_of_utc() {
    let text = grok_usage_text_in("IST-5:30");
    assert!(text.starts_with("Grok usage from xAI, updated 13:44 IST\n"), "{text}");
    assert!(text.contains("resets Oct 15, 2026 07:30 IST\n"), "{text}");
}

fn codex_entry(profile: Option<codex::Profile>, breakdown: Option<codex::Breakdown>) -> Entry {
    Entry {
        codex: Some(Stamped {
            at_ms: UnixMillis::new(AT),
            value: codex::Usage {
                plan: "plus".to_owned(),
                limits: vec![codex::Limit {
                    name: "codex".to_owned(),
                    reached: false,
                    primary: Some(codex::Window {
                        used_percent: 42.0,
                        window_seconds: 18000,
                        resets_at_ms: Some(AT + 2 * HOUR),
                    }),
                    secondary: None,
                }],
                credits: Some(codex::Credits {
                    has_credits: false,
                    unlimited: false,
                    balance: None,
                }),
                spend_limit_reached: false,
                profile,
                breakdown,
            },
        }),
        ..Entry::default()
    }
}

#[test]
fn usage_text_and_json_render_a_codex_plans_limits() {
    let _zone = pin_zone(Zone::utc());
    let profile = codex::Profile {
        name: Some("samdoe".to_owned()),
        as_of_day: Some(UtcDay::new(20737)),
        lifetime_tokens: Some(315_686_778_511),
        peak_day_tokens: Some(11_594_630_891),
        longest_turn_seconds: Some(110_473),
        streak_days: Some(132),
        best_streak_days: Some(132),
        chats: Some(11374),
        fast_mode_percent: Some(66.5),
        reasoning: Some("xhigh".to_owned()),
        reasoning_percent: Some(85.1),
        days: vec![
            codex::Day {
                day: UtcDay::new(20736),
                tokens: 52_293_426,
            },
            codex::Day {
                day: UtcDay::new(20737),
                tokens: 39_877_412,
            },
        ],
    };
    let breakdown = codex::Breakdown {
        days: vec![codex::BreakdownDay {
            day: UtcDay::new(20737),
            models: vec![
                codex::ModelValue {
                    model: "gpt-6.1-sol".to_owned(),
                    speed: "fast".to_owned(),
                    value: 3.0,
                },
                codex::ModelValue {
                    model: "gpt-6.1-sol".to_owned(),
                    speed: "standard".to_owned(),
                    value: 1.0,
                },
            ],
            surfaces: vec![codex::SurfaceValue {
                surface: "desktop_app".to_owned(),
                value: 4.0,
            }],
        }],
    };
    let with_profile = codex_entry(Some(profile), Some(breakdown));
    let snap = snapshot(
        Some(&with_profile),
        Status::Ready,
        Some(Scope::Codex),
        "codex (ChatGPT)",
    );
    assert_eq!(
        Document::new(&snap, Period::Month).text(),
        concat!(
            "Codex usage from ChatGPT for samdoe, updated 08:14 UTC\n",
            "Tokens        39877412 today, 92170838 7d, 92170838 month, 315686778511 lifetime\n",
            "Record        peak day 11594630891 tokens, longest chat 30h 41m, streak 132 days (best 132), 11374 chats\n",
            "Habits        fast mode 67%, reasoning xhigh (85%)\n",
            "Share by model (month): gpt-6.1-sol fast 75.0%, gpt-6.1-sol standard 25.0%\n",
            "Share by surface (month): desktop app 100.0%\n",
            "Plan          plus\nCredits       none\nSpend limit   not reached\n\nLimits\n- codex (5h window): 42% used, resets 10:14 UTC\n",
        )
    );

    let plain = codex_entry(None, None);
    let snap = snapshot(Some(&plain), Status::Ready, Some(Scope::Codex), "codex (ChatGPT)");
    let document = Document::new(&snap, Period::Month);
    assert_eq!(
        document.text(),
        "Codex usage from ChatGPT, updated 08:14 UTC\nPlan          plus\nCredits       none\nSpend limit   not reached\n\nLimits\n- codex (5h window): 42% used, resets 10:14 UTC\n"
    );

    let root = parse(&document.json());
    assert_eq!(root["source"], "chatgpt");
    assert_eq!(root["fetched_at_ms"], AT);
    assert_eq!(root["codex"]["plan"], "plus");
    assert_eq!(root["codex"]["limits"][0]["primary"]["window_seconds"], 18000);
}

#[test]
fn text_from_a_service_cannot_drive_the_terminal() {
    let mut entry = codex_entry(None, None);
    if let Some(codex) = &mut entry.codex {
        codex.value.plan = "plus\u{1b}[31m\r".to_owned();
    }
    let snap = snapshot(Some(&entry), Status::Ready, Some(Scope::Codex), "");
    let text = Document::new(&snap, Period::Month).text();
    assert!(!text.contains('\u{1b}'));
    assert!(!text.contains('\r'));
}
