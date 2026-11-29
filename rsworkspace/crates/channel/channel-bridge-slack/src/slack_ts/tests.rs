use super::SlackTs;

#[test]
fn a_timestamp_renders_exactly_as_slack_wrote_it() {
    let ts = SlackTs::new("1700000000.000100").expect("ts");
    assert_eq!(ts.to_string(), "1700000000.000100");
    assert_eq!(ts.seconds(), 1_700_000_000);
    assert_eq!(serde_json::to_string(&ts).expect("json"), r#""1700000000.000100""#);
}

#[test]
fn what_is_not_a_timestamp_is_refused() {
    for raw in [
        "",
        "1700000000",
        "1700000000.1",
        "x.000100",
        "1700000000.00010a",
        ".000100",
    ] {
        assert!(SlackTs::new(raw).is_err(), "{raw:?}");
    }
}
