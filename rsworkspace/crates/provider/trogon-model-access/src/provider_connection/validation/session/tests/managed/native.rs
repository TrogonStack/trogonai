pub(super) const FIRST: &str = r#" {
    "system":"Use the provided tools.", "model":"claude-sonnet-4-6",
    "tools":[{"name":"read","input_schema":{"type":"object"}}],
    "messages":[{"role":"user","content":"Read the file."}],
    "stream":true, "max_tokens":1024
} "#;
pub(super) const TOOL: &str = "event: content_block_start\r\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"step\",\"name\":\"read\",\"input\":{}}}\r\n\r\nevent: message_stop\r\ndata: {\"type\":\"message_stop\"}\r\n\r\n";
pub(super) const FOLLOW_UP: &str = r#"{
    "model":"claude-sonnet-4-6", "max_tokens":256,
    "messages":[{"role":"user","content":"Read the file."},
        {"role":"assistant","content":[{"type":"tool_use","name":"read","id":"step","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"step","content":"Hello"}]}]
}"#;
pub(super) const ANSWER: &str =
    r#" { "content": [{"type":"text","text":"Hello"}], "stop_reason":"end_turn", "extension":true } "#;
pub(super) const COUNT: &str =
    r#"{"model":"claude-sonnet-4-6","system":"Count this","messages":[{"role":"user","content":"Hello"}]}"#;
pub(super) const TOKENS: &str = r#"{ "input_tokens": 11 }"#;
