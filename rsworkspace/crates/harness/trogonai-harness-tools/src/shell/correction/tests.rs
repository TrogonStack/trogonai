use serde_json::json;
use trogonai_harness_contracts::failure::FieldCorrection;

use super::*;

fn retry_request(body: &str) -> Map<String, Value> {
    let root: Value = serde_json::from_str(body).expect("correction json");
    root.get("error")
        .and_then(|error| error.get("retry_with"))
        .and_then(Value::as_object)
        .expect("retry_with")
        .clone()
}

#[test]
fn request_correction_suggests_only_unambiguous_repairs_without_executing() {
    let cases = [
        (
            json!({"command":"sleep 30","timeout_ms":"40000","yield_time_ms":"30000"}),
            Some(json!({"action":"run","command":"sleep 30","yield_time_ms":30000,"timeout_ms":40000})),
        ),
        (
            json!({"request":{"command":"sleep 30"},"yield_time_ms":"30000"}),
            Some(json!({"action":"run","command":"sleep 30","yield_time_ms":30000})),
        ),
        (
            json!({"action":"run","command":"true","background":null}),
            Some(json!({"action":"run","command":"true"})),
        ),
        (
            json!({"request":"{\"action\":\"run\",\"command\":\"true\"}"}),
            Some(json!({"action":"run","command":"true"})),
        ),
        (
            json!({"action":"interact","session_id":"shell-t","yield_time_ms":"1000","unused":null}),
            Some(json!({"action":"interact","yield_time_ms":1000,"session_id":"shell-t"})),
        ),
        (json!({"command":"true","tty":true}), None),
        (json!({}), None),
        (json!({"action":null,"command":"true"}), None),
        (json!({"session_id":"shell-t"}), None),
        (json!({"command":"true","session_id":"shell-t"}), None),
        (json!({"action":"run","command":"true","background":true}), None),
        (
            json!({"action":"run","command":"true","profile":"clean","shell":{"kind":"executable","path":"/bin/bash"}}),
            None,
        ),
        (
            json!({"action":"run","command":"true","yield_time_ms":300001}),
            Some(json!({"action":"run","command":"true","yield_time_ms":300000})),
        ),
        (
            json!({"request":{"action":"run","command":"true","yield_time_ms":"1000","timeout_ms":0}}),
            None,
        ),
        (
            json!({"action":"run","command":"true","yield_time_ms":4294967296u64}),
            None,
        ),
        (json!({"action":"stop","session_id":"shell-t","force":"true"}), None),
        (
            json!({"request":{"action":"run","command":"true"},"command":"false"}),
            None,
        ),
    ];
    for (input, expected) in cases {
        // Matches decode's `session_child_capability == null` test context.
        let body = request_correction(&input, false);
        assert!(body.contains("invalid_shell_request"), "{body}");
        assert!(body.contains("\"executed\":false"), "{body}");
        assert!(FieldCorrection::inspect(&body).is_some(), "{body}");
        if let Some(expected) = expected {
            let request = retry_request(&body);
            assert_eq!(Value::Object(request), expected);
            super::super::decode::try_decode(&expected).expect("retry decodes");
        } else {
            assert!(!body.contains("\"retry_with\""), "{body}");
        }
    }
}

#[test]
fn corrections_name_fields_without_a_request_prefix_and_retry_flat() {
    let body = request_correction(
        &json!({"request":{"action":"interact","session_id":"shell-r","command":"x"}}),
        true,
    );
    assert!(!body.contains("request."), "{body}");
    assert!(body.contains("shell takes no request wrapper"), "{body}");
    assert!(body.contains("command is not accepted for interact."), "{body}");

    let flat = request_correction(&json!({"action":"run","command":"true","tty":"yes"}), true);
    assert!(!flat.contains("request."), "{flat}");
    assert!(flat.contains("tty must be a boolean."), "{flat}");
    let root: Value =
        serde_json::from_str(&request_correction(&json!({"command":"true","timeout_ms":"5"}), true)).expect("json");
    assert!(root["error"]["retry_with"].get("request").is_none());
    assert_eq!(root["error"]["retry_with"]["command"], "true");
}

#[test]
fn request_correction_canonicalizes_nested_shell_members() {
    let first = request_correction(
        &json!({
            "command":"true",
            "tty":true,
            "shell":{"kind":"executable","path":"/bin/bash","clean_start":false}
        }),
        true,
    );
    let reordered = request_correction(
        &json!({
            "shell":{"clean_start":false,"path":"/bin/bash","kind":"executable"},
            "tty":true,
            "command":"true"
        }),
        true,
    );
    assert_eq!(first, reordered);
    let omitted = request_correction(
        &json!({
            "command":"true",
            "tty":true,
            "shell":{"path":"/bin/bash","kind":"executable"}
        }),
        true,
    );
    assert!(!omitted.contains("clean_start"));
}

#[test]
fn keys_that_are_not_a_list_are_repaired_into_one() {
    for (keys, repaired) in [
        (json!("[\"down\",\"enter\"]"), json!(["down", "enter"])),
        (json!("ctrl-c"), json!(["ctrl-c"])),
    ] {
        let body = request_correction(&json!({"action":"interact","session_id":"shell-r","keys":keys}), true);
        let retry = Value::Object(retry_request(&body));
        assert_eq!(
            retry,
            json!({"action":"interact","session_id":"shell-r","keys":repaired})
        );
        super::super::decode::try_decode(&retry).expect("retry decodes");
    }
}

#[test]
fn an_unknown_key_is_refused_with_the_names_that_work() {
    for keys in [
        json!(["C-c"]),
        json!("\u{2193}"),
        json!(["down", 3]),
        json!({"key":"up"}),
    ] {
        let body = request_correction(&json!({"action":"interact","session_id":"shell-r","keys":keys}), true);
        assert!(
            body.contains("keys must be a list of enter, esc, tab, backspace, up, down, left, right, ctrl-c, ctrl-d"),
            "{body}"
        );
        assert!(!body.contains("\"retry_with\""), "{body}");
    }
}

#[test]
fn keys_need_a_saved_session() {
    let body = request_correction(
        &json!({"action":"interact","session_id":"shell-r","keys":["enter"]}),
        false,
    );
    assert!(
        body.contains("Interactive Shell fields require a saved session."),
        "{body}"
    );
    assert!(!body.contains("\"retry_with\""), "{body}");
}
