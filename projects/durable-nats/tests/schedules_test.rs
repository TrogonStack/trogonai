//! Cron expression parsing and NATS cron format tests.

use durable_nats::cron::{nats_cron, parse_cron};

#[test]
fn nats_cron_prepends_seconds_for_5_field_exprs() {
    let cases: &[(&str, &str)] = &[
        ("* * * * *", "0 * * * * *"),
        ("30 9 * * 1-5", "0 30 9 * * 1-5"),
        ("0 * * * * *", "0 * * * * *"),
        ("0 30 9 * * 1-5", "0 30 9 * * 1-5"),
    ];
    for (input, want) in cases {
        let got = nats_cron(input);
        assert_eq!(got, *want, "nats_cron({input:?}) = {got:?}, want {want:?}");
    }
}

#[test]
fn parse_cron_accepts_5_and_6_field_exprs() {
    let valid: &[&str] = &["* * * * *", "0 * * * * *", "30 9 * * 1-5", "0 30 9 * * 1-5"];
    for s in valid {
        assert!(parse_cron(s).is_ok(), "parse_cron({s:?}) unexpected error");
    }
    let invalid: &[&str] = &["* * * *", "* * * * * * *", "not a cron", ""];
    for s in invalid {
        assert!(
            parse_cron(s).is_err(),
            "parse_cron({s:?}) expected error, got Ok"
        );
    }
}
