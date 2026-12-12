#[test]
fn all_methods_have_local_input_schemas() {
    let tools = super::tools().unwrap();
    assert_eq!(tools.len(), super::METHODS.len());
    assert!(tools.iter().any(|t| t.name == "board_write_message"));
    for tool in tools {
        let schema = serde_json::to_string(&tool.input_schema).unwrap();
        assert!(!schema.contains("#/components/schemas/"));
    }
}

#[test]
fn a_gateway_location_input_accepts_exactly_one_known_place() {
    let tool = super::tools()
        .unwrap()
        .into_iter()
        .find(|t| t.name == "board_bind_gateway_location")
        .unwrap();
    let schema = serde_json::Value::Object(tool.input_schema.as_ref().clone());
    let validator = jsonschema::draft202012::new(&schema).unwrap();
    let request = |location: serde_json::Value| {
        serde_json::json!({
            "boardId": "B01",
            "integration": {"source": "slack", "integrationId": "support"},
            "location": location,
        })
    };
    let slack = serde_json::json!({"teamId": "T01", "channelId": "C01"});
    let github = serde_json::json!({"repositoryId": "42"});
    assert!(validator.is_valid(&request(serde_json::json!({"slackChannel": slack}))));
    assert!(validator.is_valid(&request(serde_json::json!({"githubRepository": github}))));
    assert!(!validator.is_valid(&request(serde_json::json!({}))));
    assert!(!validator.is_valid(&request(
        serde_json::json!({"slackChannel": slack, "githubRepository": github})
    )));
    assert!(!validator.is_valid(&request(serde_json::json!({"slackChannel": slack, "unknown": true}))));
}
