use super::*;
use crate::shell::fields::{INTERACTIVE_FIELDS, SESSION_FIELDS, ShellSurface, contract_for};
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
        let mut allowed: Vec<&str> = surface
            .actions()
            .iter()
            .flat_map(|action| contract_for(surface, *action).allowed.iter().copied())
            .collect();
        allowed.sort_unstable();
        allowed.dedup();
        let mut sorted = advertised.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, allowed, "{surface:?}");

        for name in &advertised {
            if name == "action" {
                continue;
            }
            let description = schema["properties"][name.as_str()]["description"]
                .as_str()
                .expect("every field is described");
            let owner = surface
                .actions()
                .iter()
                .find(|action| description.starts_with(action.label()))
                .unwrap_or_else(|| panic!("{name} description names no action"));
            assert!(
                contract_for(surface, *owner).allowed.contains(&name.as_str()),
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
    }
    for field in SESSION_FIELDS {
        assert!(session.iter().any(|name| name == field), "shell_session lacks {field}");
    }
}

#[test]
fn shell_session_advertises_only_what_shell_cannot_do() {
    let session = json_names(&session_input_schema().to_json());
    let mut expected = vec!["action", "command", "cwd", "force", "session_id", "yield_time_ms"];
    expected.extend(SESSION_FIELDS);
    let mut sorted = session.clone();
    sorted.sort_unstable();
    expected.sort_unstable();
    assert_eq!(sorted, expected);
    // A provider that cannot defer `shell_session` sends it on every request, so it must cost
    // less than `shell` itself.
    let bytes =
        |surface: ShellSurface| input_schema_for(surface).to_json().to_string().len() + description_for(surface).len();
    assert!(bytes(ShellSurface::Session) < bytes(ShellSurface::Shell));
    let shell_text = format!("{DESCRIPTION}{}", input_schema().to_json());
    for (name, property) in session_input_schema().to_json()["properties"]
        .as_object()
        .into_iter()
        .flatten()
    {
        if let Some(text) = property["description"].as_str() {
            assert!(!shell_text.contains(text), "{name} repeats shell's text");
        }
    }
}

#[test]
fn each_surface_takes_the_same_actions_as_the_runtime() {
    for surface in ShellSurface::ALL {
        let labels: Vec<&str> = surface.actions().iter().map(|action| action.label()).collect();
        assert_eq!(
            input_schema_for(surface).to_json()["properties"]["action"]["enum"],
            serde_json::json!(labels),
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
    for omitted in ["shell", "tty", "reload", "chars", "keys"] {
        assert!(!advertised.iter().any(|name| name == omitted), "{omitted}");
    }
    for kept in ["action", "command", "session_id", "yield_time_ms", "force"] {
        assert!(advertised.iter().any(|name| name == kept), "{kept}");
    }
}

#[test]
fn shell_session_types_the_wait_it_accepts() {
    let schema = session_input_schema().to_json();
    assert_eq!(schema["properties"]["yield_time_ms"]["type"], "integer");
}

#[test]
fn shell_session_advertises_the_stop_its_decoder_accepts() {
    let schema = session_input_schema().to_json();
    let actions = schema["properties"]["action"]["enum"].as_array().expect("action enum");
    assert!(actions.iter().any(|action| action == "stop"));
    assert_eq!(schema["properties"]["force"]["type"], "boolean");
}

#[test]
fn shell_session_names_the_keys_it_presses_and_spells_none_of_them_in_chars() {
    let schema = session_input_schema().to_json();
    let keys = &schema["properties"]["keys"];
    assert_eq!(keys["type"], "array");
    assert_eq!(keys["items"]["type"], "string");
    assert_eq!(
        keys["items"]["enum"],
        serde_json::json!([
            "enter",
            "esc",
            "tab",
            "backspace",
            "up",
            "down",
            "left",
            "right",
            "ctrl-c",
            "ctrl-d"
        ])
    );
    let described = |name: &str| {
        schema["properties"][name]["description"]
            .as_str()
            .expect("a description")
            .to_owned()
    };
    assert!(described("keys").contains(r#"["down","down","enter"]"#));
    assert!(described("chars").contains(r#""ledger\n""#));
    // Models typed these spellings instead of pressing the key (#2827).
    for spelling in ["U+", "\\u", "\\x", "^C"] {
        assert!(!schema.to_string().contains(spelling), "{spelling}");
    }
}
