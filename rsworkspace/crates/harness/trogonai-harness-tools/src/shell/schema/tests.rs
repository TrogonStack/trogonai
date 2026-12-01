use super::*;
use crate::shell::fields::contract;
use serde_json::Value;

fn json_names(schema: &Value) -> Vec<String> {
    schema["properties"]
        .as_object()
        .expect("a flat schema has properties")
        .keys()
        .cloned()
        .collect()
}

#[test]
fn the_advertised_shape_is_one_flat_object() {
    let schema = input_schema().to_json();
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["required"], serde_json::json!(["action"]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["properties"]["action"]["enum"],
        serde_json::json!(["run", "interact", "stop"])
    );
    let text = schema.to_string();
    assert!(!text.contains("oneOf"));
    assert!(!text.contains("\"request\""));
}

#[test]
fn every_advertised_field_matches_the_runtime_contract() {
    let schema = input_schema().to_json();
    let advertised = json_names(&schema);
    let mut allowed: Vec<&str> = Action::ALL
        .into_iter()
        .flat_map(|action| contract(action).allowed.iter().copied())
        .collect();
    allowed.sort_unstable();
    allowed.dedup();
    let mut sorted = advertised.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, allowed);

    for name in &advertised {
        let description = schema["properties"][name.as_str()]["description"]
            .as_str()
            .expect("every field is described");
        if name == "action" {
            continue;
        }
        let owner = Action::ALL
            .into_iter()
            .find(|action| description.starts_with(action.label()))
            .unwrap_or_else(|| panic!("{name} description names no action"));
        assert!(contract(owner).allowed.contains(&name.as_str()), "{name}");
    }
}

#[test]
fn process_only_schema_omits_explicit_shell_tty_and_interact_chars() {
    let schema = process_input_schema().to_json();
    assert_eq!(schema["type"], "object");
    assert!(schema.get("oneOf").is_none());
    let advertised = json_names(&schema);
    for omitted in ["shell", "tty", "reload", "chars"] {
        assert!(!advertised.iter().any(|name| name == omitted), "{omitted}");
    }
    for kept in ["action", "command", "session_id", "yield_time_ms", "force"] {
        assert!(advertised.iter().any(|name| name == kept), "{kept}");
    }
}
