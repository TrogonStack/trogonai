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
