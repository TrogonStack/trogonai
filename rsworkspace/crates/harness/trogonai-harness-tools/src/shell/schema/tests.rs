use super::*;
use crate::shell::fields::{INTERACTIVE_FIELDS, ShellSurface, contract_for};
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
    for surface in ShellSurface::ALL {
        let schema = input_schema_for(surface).to_json();
        let advertised = json_names(&schema);
        let mut allowed: Vec<&str> = Action::ALL
            .into_iter()
            .flat_map(|action| contract_for(surface, action).allowed.iter().copied())
            .collect();
        allowed.sort_unstable();
        allowed.dedup();
        let mut sorted = advertised.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, allowed, "{surface:?}");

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
            assert!(
                contract_for(surface, owner).allowed.contains(&name.as_str()),
                "{surface:?} {name}"
            );
        }
    }
}

#[test]
fn shell_leaves_the_interactive_fields_to_shell_session() {
    let shell = json_names(&input_schema().to_json());
    let session = json_names(&session_input_schema().to_json());
    for field in INTERACTIVE_FIELDS {
        assert!(!shell.iter().any(|name| name == field), "shell advertises {field}");
        assert!(session.iter().any(|name| name == field), "shell_session lacks {field}");
    }
    for field in &shell {
        assert!(session.contains(field), "shell_session lacks {field}");
    }
    assert!(input_schema().to_json().to_string().len() < session_input_schema().to_json().to_string().len());
}

#[test]
fn each_surface_takes_the_same_actions_as_the_runtime() {
    for surface in ShellSurface::ALL {
        assert_eq!(
            input_schema_for(surface).to_json()["properties"]["action"]["enum"],
            serde_json::json!(["run", "interact", "stop"]),
            "{surface:?}"
        );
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
