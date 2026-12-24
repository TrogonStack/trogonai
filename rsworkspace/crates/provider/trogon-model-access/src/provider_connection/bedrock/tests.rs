use super::*;

#[test]
fn converse_request_preserves_the_grant_wire_encoding() {
    let text = "hello\n\"model\"";
    let expected = serde_json::json!({
        "messages": [{"role":"user","content":[{"text":text}]}],
        "inferenceConfig": {"maxTokens": 4096}
    });
    assert_eq!(
        request_body(text, 4096).unwrap(),
        serde_json::to_vec(&expected).unwrap()
    );
}

#[test]
fn only_exact_regional_model_paths_are_admitted() {
    let url = BASE_URL;
    assert_eq!(
        converse_uri(url, MODEL).unwrap().to_string(),
        format!("{url}/model/amazon.nova-micro-v1%3A0/converse")
    );
    assert!(base_url("us-west-2").is_none());
    assert!(converse_uri(&format!("{BASE_URL}/"), MODEL).is_none());
    assert!(converse_uri(BASE_URL, "amazon.nova-micro-v1:1").is_none());
    assert!(base_url("eu-west-1").is_none());
}

#[test]
fn only_complete_text_replies_with_consistent_usage_are_admitted() {
    let response = serde_json::json!({
        "stopReason":"end_turn",
        "output":{"message":{"role":"assistant","content":[{"text":"OK"}]}},
        "usage":{"inputTokens":4,"outputTokens":1,"totalTokens":5},
        "metrics":{"latencyMs":35}
    });
    let decode = |r: &serde_json::Value| decode_response(r.to_string().as_bytes());
    assert_eq!(decode(&response).unwrap().text, "OK");
    for (pointer, value) in [
        ("/stopReason", serde_json::json!("max_tokens")),
        ("/output/message/role", serde_json::json!("user")),
        (
            "/output/message/content",
            serde_json::json!([{"text":"x","toolUse":{}}]),
        ),
        (
            "/output/message/content",
            serde_json::json!([{"text":"x"},{"text":"y"}]),
        ),
        ("/usage/totalTokens", serde_json::json!(1)),
        ("/usage", serde_json::json!([4, 1, 5])),
        ("/output/message/content", serde_json::json!([["OK"]])),
    ] {
        let mut bad = response.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(decode(&bad).is_none());
    }
}
