use super::{CommandLine, ScriptChange};
use crate::constants::MAX_REPORTED_COMMAND_BYTES;
use crate::file_change::{ChangedPath, FileChange};

#[test]
fn a_command_is_named_on_one_line_without_its_secrets_and_never_too_long() {
    let line = CommandLine::of("export API_TOKEN=sk-live-0123456789abcdef0123456789\nmake");
    assert!(!line.as_str().contains("0123456789abcdef"), "{line}");
    assert!(!line.to_string().contains('\n'), "{line}");

    let long = CommandLine::of(&format!("first {} last", "x".repeat(5_000)));
    assert!(long.as_str().len() <= MAX_REPORTED_COMMAND_BYTES);
    assert!(
        long.as_str().starts_with("first") && long.as_str().ends_with("last"),
        "{long}"
    );
}

#[test]
fn a_file_change_is_stored_as_it_was_before_commands_were() {
    let file = FileChange::Edited {
        path: ChangedPath::new("a.txt"),
    };
    let stored = serde_json::to_value(ScriptChange::from(file.clone())).expect("json");
    assert_eq!(stored, serde_json::to_value(&file).expect("json"));
    assert_eq!(
        serde_json::from_value::<ScriptChange>(stored).expect("a change"),
        ScriptChange::File(file)
    );

    let command = ScriptChange::ran(CommandLine::of("make"));
    let stored = serde_json::to_value(&command).expect("json");
    assert_eq!(stored, serde_json::json!({"kind": "command", "command": "make"}));
    assert_eq!(
        serde_json::from_value::<ScriptChange>(stored).expect("a command"),
        command
    );
    let unknown = serde_json::json!({"kind": "command", "command": "make", "cwd": "/w"});
    assert!(serde_json::from_value::<ScriptChange>(unknown).is_err());
}
