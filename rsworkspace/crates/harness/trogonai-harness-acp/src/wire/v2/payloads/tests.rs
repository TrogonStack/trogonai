use super::*;
use crate::wire::{ConfigCategory, ConfigChoice, ConfigOption, SessionSummary, SlashCommand};

fn option(description: Option<&'static str>, category: ConfigCategory) -> ConfigOption {
    ConfigOption {
        id: "mode",
        name: "Mode",
        description,
        category,
        current: "review".to_owned(),
        choices: vec![
            ConfigChoice {
                value: "review".to_owned(),
                name: "Review".to_owned(),
                description: Some("Ask first".to_owned()),
                permission_mode: Some("ask".to_owned()),
            },
            ConfigChoice {
                value: "code".to_owned(),
                name: "Code".to_owned(),
                description: None,
                permission_mode: None,
            },
        ],
    }
}

#[test]
fn bodies_serialize_to_the_exact_bytes_the_json_macro_produced() {
    assert_eq!(prompt_response("m1").to_string(), r#"{"messageId":"m1"}"#);
    assert_eq!(
        permission_option("allow_once", "Allow once", "allow_once").to_string(),
        r#"{"optionId":"allow_once","name":"Allow once","kind":"allow_once"}"#
    );
    assert_eq!(
        sessions(&[SessionSummary {
            session_id: "s1".to_owned(),
            cwd: "/work".to_owned(),
            updated_at: "2024-01-01T00:00:00Z".to_owned(),
        }])
        .to_string(),
        r#"{"sessions":[{"sessionId":"s1","cwd":"/work","updatedAt":"2024-01-01T00:00:00Z"}]}"#
    );
    assert_eq!(sessions(&[]).to_string(), r#"{"sessions":[]}"#);
    let full = option(Some("How to ask"), ConfigCategory::Mode);
    let choices: Vec<Value> = full.choices.iter().map(config_choice).collect();
    assert_eq!(
        choices.iter().map(Value::to_string).collect::<Vec<_>>(),
        [
            r#"{"value":"review","name":"Review","description":"Ask first","_meta":{"trogonai/permissionMode":"ask"}}"#,
            r#"{"value":"code","name":"Code"}"#,
        ]
    );
    assert_eq!(
        config_option(&full, Some("mode"), choices.clone()).to_string(),
        concat!(
            r#"{"configId":"mode","name":"Mode","description":"How to ask","category":"mode","type":"select","#,
            r#""currentValue":"review","options":[{"value":"review","name":"Review","description":"Ask first","#,
            r#""_meta":{"trogonai/permissionMode":"ask"}},{"value":"code","name":"Code"}]}"#
        )
    );
    assert_eq!(
        config_option(&option(None, ConfigCategory::Other), None, Vec::new()).to_string(),
        r#"{"configId":"mode","name":"Mode","type":"select","currentValue":"review","options":[]}"#
    );
    assert_eq!(
        config_options(vec![prompt_response("m")]).to_string(),
        r#"{"configOptions":[{"messageId":"m"}]}"#
    );
    assert_eq!(
        slash_command(&SlashCommand {
            name: "help",
            description: "Shows help",
            input_hint: Some("topic"),
        })
        .to_string(),
        r#"{"type":"command","name":"help","description":"Shows help","input":{"type":"text","hint":"topic"}}"#
    );
    assert_eq!(
        slash_command(&SlashCommand {
            name: "help",
            description: "Shows help",
            input_hint: None,
        })
        .to_string(),
        r#"{"type":"command","name":"help","description":"Shows help"}"#
    );
}
