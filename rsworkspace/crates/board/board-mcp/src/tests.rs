#[test]
fn all_methods_have_local_input_schemas() {
    let tools = super::tools(None).unwrap();
    assert_eq!(tools.len(), super::METHODS.len());
    assert!(tools.iter().any(|t| t.name == "board_write_message"));
    for tool in tools {
        let schema = serde_json::to_string(&tool.input_schema).unwrap();
        assert!(!schema.contains("#/components/schemas/"));
    }
}

#[test]
fn a_gateway_location_input_accepts_exactly_one_known_place() {
    let tool = super::tools(None)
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

fn tool(default_board: Option<&str>, name: &str) -> rmcp::model::Tool {
    super::tools(default_board)
        .unwrap()
        .into_iter()
        .find(|t| t.name == name)
        .unwrap()
}

#[test]
fn a_task_change_accepts_one_action_and_refuses_unknown_keys() {
    let schema = serde_json::Value::Object(tool(None, "board_change_task").input_schema.as_ref().clone());
    let validator = jsonschema::draft202012::new(&schema).unwrap();
    let mut request = serde_json::json!({"boardId": "brd_1", "taskId": "tsk_1", "unblock": {}});
    assert!(validator.is_valid(&request));
    request["unknown"] = true.into();
    assert!(!validator.is_valid(&request));
}

#[test]
fn no_openapi_schema_closes_itself_against_its_own_branches() {
    fn visit(at: &str, value: &serde_json::Value, closed: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                let composed = ["allOf", "anyOf", "oneOf"].iter().any(|key| map.contains_key(*key));
                if composed && map.get("additionalProperties") == Some(&false.into()) {
                    closed.push(at.to_owned());
                }
                for (key, child) in map {
                    visit(&format!("{at}/{key}"), child, closed);
                }
            }
            serde_json::Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    visit(&format!("{at}/{index}"), child, closed);
                }
            }
            _ => {}
        }
    }
    let doc = serde_yaml_ng::from_str(include_str!("../../board-client/openapi.yaml")).unwrap();
    let mut closed = Vec::new();
    visit("", &doc, &mut closed);
    assert!(
        closed.is_empty(),
        "`additionalProperties: false` ignores the branches: {closed:?}"
    );
}

#[test]
fn every_tool_has_a_description_of_several_words() {
    for tool in super::tools(None).unwrap() {
        let description = tool.description.as_deref().unwrap_or_default();
        assert!(
            description.split_whitespace().count() >= 3,
            "{}: {description}",
            tool.name
        );
    }
}

#[test]
fn the_worker_loop_tools_say_where_their_inputs_come_from() {
    let describe = |name: &str| tool(None, name).description.unwrap().to_string();
    let claim = describe("board_claim_next");
    assert!(claim.contains("channel") && claim.contains("lease epoch"), "{claim}");
    let change = describe("board_change_task");
    assert!(
        change.contains("completeWithReply") && change.contains("lease epoch"),
        "{change}"
    );
    let list = describe("board_list_tasks");
    assert!(list.contains("channel *"), "{list}");
}

#[test]
fn claim_next_describes_its_channel() {
    let schema = serde_json::Value::Object(tool(None, "board_claim_next").input_schema.as_ref().clone());
    let channel = schema["properties"]["channel"]["description"].as_str().unwrap();
    assert!(channel.contains("Required") && channel.contains('*'), "{channel}");
}

#[test]
fn the_board_id_input_states_its_format_and_default() {
    let help = |default: Option<&str>| {
        let schema = serde_json::Value::Object(tool(default, "board_claim_next").input_schema.as_ref().clone());
        schema["properties"]["boardId"]["description"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let without = help(None);
    assert!(without.contains("brd_") && without.contains("Required"), "{without}");
    let with = help(Some("brd_01hzx3k5m7n9p1q3r5s7t9v0w2"));
    assert!(with.contains("defaults to `brd_01hzx3k5m7n9p1q3r5s7t9v0w2`"), "{with}");
}

#[test]
fn the_dashboard_views_keep_an_empty_board_id_to_mean_the_dashboard() {
    let (tools, board_tools) = super::tools_and_boards(Some("brd_01hzx3k5m7n9p1q3r5s7t9v0w2")).unwrap();
    assert!(board_tools.contains("board_claim_next"));
    for name in [
        "board_list_issue_views",
        "board_save_issue_view",
        "board_delete_issue_view",
    ] {
        assert!(!board_tools.contains(name), "{name}");
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        let help = tool.input_schema["properties"]["boardId"]["description"]
            .as_str()
            .unwrap();
        assert!(help.contains("dashboard"), "{name}: {help}");
    }
}

#[test]
fn listing_boards_needs_no_board_so_it_never_takes_the_default() {
    let (tools, board_tools) = super::tools_and_boards(Some("brd_01hzx3k5m7n9p1q3r5s7t9v0w2")).unwrap();
    assert!(!board_tools.contains("board_list_boards"));
    let tool = tools.iter().find(|tool| tool.name == "board_list_boards").unwrap();
    assert!(
        tool.description
            .as_deref()
            .is_some_and(|d| d.contains("boards you can read")),
        "{:?}",
        tool.description
    );
}

#[test]
fn an_optional_board_filter_is_not_a_board_the_tool_works_on() {
    assert!(super::board_pointer(&tool(None, "board_claim_next").input_schema).is_some());
    assert!(super::board_pointer(&tool(None, "board_list_tenant_issue_definitions").input_schema).is_none());
    assert!(super::board_pointer(&tool(None, "board_discover_issues").input_schema).is_none());
}

#[test]
fn a_board_id_nested_under_all_of_still_takes_the_default_board() {
    let (tools, board_tools) = super::tools_and_boards(Some("brd_01hzx3k5m7n9p1q3r5s7t9v0w2")).unwrap();
    for name in ["board_change_task", "board_write_message", "board_mutate_board"] {
        assert!(board_tools.contains(name), "{name}");
        let tool = tools.iter().find(|tool| tool.name == name).unwrap();
        let help = tool
            .input_schema
            .get("allOf")
            .and_then(|parts| parts.as_array())
            .and_then(|parts| {
                parts
                    .iter()
                    .find_map(|part| part.pointer("/properties/boardId/description"))
            })
            .and_then(|help| help.as_str())
            .unwrap_or_else(|| panic!("{name}: no boardId description under allOf"));
        assert!(help.contains("defaults to"), "{name}: {help}");
    }
}

#[test]
fn the_instructions_name_the_default_board_or_how_to_set_one() {
    let with = super::instructions(Some("brd_01hzx3k5m7n9p1q3r5s7t9v0w2"));
    assert!(
        with.contains("default board is `brd_01hzx3k5m7n9p1q3r5s7t9v0w2`"),
        "{with}"
    );
    let without = super::instructions(None);
    assert!(
        without.contains("BOARD_ID") && without.contains("pass boardId"),
        "{without}"
    );
    assert!(without.contains("board_claim_next") && without.contains("board_change_task"));
    assert!(with.contains("board_list_boards"), "{with}");
    assert!(without.contains("board_list_boards"), "{without}");
}
