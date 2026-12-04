use super::*;

#[test]
fn results_serialize_to_the_exact_bytes_the_json_macro_produced() {
    let context = serde_json::from_str::<Value>(r#"{"status":"match"}"#).unwrap();
    let cases = [
        (checkpoint("abc"), r#"{"checkpoint":"abc"}"#),
        (context_result(&context), r#"{"context":{"status":"match"}}"#),
        (outcome("running"), r#"{"outcome":"running"}"#),
        (queued(3), r#"{"delivery":"queued","index":3}"#),
        (
            replayed(1, Some(2)),
            r#"{"delivery":"applied","index":1,"modelCallIndex":2}"#,
        ),
        (
            replayed(1, None),
            r#"{"delivery":"queued","index":1,"modelCallIndex":null}"#,
        ),
        (
            fork("h", "lineage", 4, true),
            r#"{"forkHandle":"h","lineage":"lineage","revision":4,"inFlight":true}"#,
        ),
        (
            fork("h", "lineage", 0, false),
            r#"{"forkHandle":"h","lineage":"lineage","revision":0,"inFlight":false}"#,
        ),
        (cancel_request(7), r#"{"requestId":7}"#),
        (empty(), "{}"),
    ];
    for (value, expected) in cases {
        assert_eq!(value.to_string(), expected);
    }
}
