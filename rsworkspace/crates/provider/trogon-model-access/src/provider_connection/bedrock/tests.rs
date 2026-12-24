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
fn invoke_model_request_uses_the_nova_messages_schema() {
    let text = "hello\n\"model\"";
    let body: serde_json::Value = serde_json::from_slice(&invoke_request_body(text, 4096).unwrap()).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "schemaVersion": "messages-v1",
            "messages": [{"role":"user","content":[{"text":text}]}],
            "inferenceConfig": {"maxTokens": 4096}
        })
    );
    assert_ne!(
        invoke_request_body(text, 4096).unwrap(),
        request_body(text, 4096).unwrap()
    );
}

#[test]
fn neither_api_admits_an_unreviewed_endpoint_or_model() {
    assert_eq!(
        invoke_model_uri(BASE_URL, MODEL).unwrap().to_string(),
        format!("{BASE_URL}/model/amazon.nova-micro-v1%3A0/invoke")
    );
    for uri in [converse_uri, invoke_model_uri] {
        for base_url in [
            "https://bedrock-runtime.us-west-2.amazonaws.com",
            "https://bedrock-runtime.us-east-1.amazonaws.com/",
            "http://bedrock-runtime.us-east-1.amazonaws.com",
            "https://bedrock.us-east-1.amazonaws.com",
        ] {
            assert!(uri(base_url, MODEL).is_none(), "{base_url}");
        }
        // Being offered by AWS in the reviewed region does not review a model.
        for model in [
            "amazon.nova-micro-v1:1",
            "amazon.nova-lite-v1:0",
            "amazon.nova-pro-v1:0",
            "us.amazon.nova-micro-v1:0",
            "arn:aws:bedrock:us-east-1::foundation-model/amazon.nova-micro-v1:0",
            "anthropic.claude-sonnet-4-5-20250929-v1:0",
        ] {
            assert!(uri(BASE_URL, model).is_none(), "{model}");
        }
    }
}

#[test]
fn invoke_model_reply_tolerates_nova_cache_counters_and_rejects_other_shapes() {
    let reply = serde_json::json!({
        "output":{"message":{"role":"assistant","content":[{"text":"OK"}]}},
        "stopReason":"end_turn",
        "usage":{"inputTokens":4,"outputTokens":1,"totalTokens":5,
                 "cacheReadInputTokenCount":0,"cacheWriteInputTokenCount":0}
    });
    assert_eq!(decode_response(reply.to_string().as_bytes()).unwrap().text, "OK");
    // Another model family's InvokeModel body must not pass as Nova output.
    let foreign = serde_json::json!({
        "type":"message","role":"assistant","content":[{"type":"text","text":"OK"}],
        "stop_reason":"end_turn","usage":{"input_tokens":4,"output_tokens":1}
    });
    assert!(decode_response(foreign.to_string().as_bytes()).is_none());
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
