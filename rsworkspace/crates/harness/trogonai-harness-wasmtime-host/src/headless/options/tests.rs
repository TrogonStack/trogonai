//! Unit tests.

use super::*;

fn args(raw: &[&str]) -> Vec<String> {
    raw.iter().map(|&value| value.to_owned()).collect()
}

#[test]
fn a_flag_error_is_reported_in_the_format_the_run_asked_for() {
    assert_eq!(requested_format(&args(&["--bogus"])), OutputFormat::Text);
    assert_eq!(requested_format(&args(&["--json", "--bogus"])), OutputFormat::Json);
    assert_eq!(
        requested_format(&args(&["--output-format", "stream-json", "--max-duration", "0"])),
        OutputFormat::StreamJson
    );
    assert_eq!(requested_format(&args(&["--output-format=json"])), OutputFormat::Json);
    assert_eq!(
        requested_format(&args(&["--", "--json"])),
        OutputFormat::Text,
        "a prompt is never read as a flag"
    );
}

#[test]
fn headless_flags_are_split_out_and_the_rest_keep_their_order() {
    let (flags, rest) = split(args(&[
        "--native",
        "--output-format",
        "stream-json",
        "--allow",
        "edit",
        "--allow-workspace-files",
        "--deny=edit: secrets/** ",
        "--max-duration",
        "30",
        "--",
        "fix",
        "the bug",
    ]))
    .expect("valid flags");
    assert_eq!(rest, args(&["--native", "--allow-workspace-files"]));
    assert_eq!(flags.output, OutputFormat::StreamJson);
    assert_eq!(
        flags.rules,
        [
            PermissionRule::new("edit", "*", PermissionAction::Allow),
            PermissionRule::new("edit", "secrets/**", PermissionAction::Deny),
        ]
    );
    assert_eq!(flags.max_duration, Some(Duration::from_secs(30)));
    assert_eq!(flags.prompt.as_deref(), Some("fix the bug"));
}

#[test]
fn unusable_flags_are_usage_errors() {
    for raw in [
        &["--max-duration", "0"][..],
        &["--max-duration", "soon"],
        &["--max-duration"],
        &["--output-format", "yaml"],
        &["--json", "--output-format", "stream-json"],
        &["--allow", ""],
        &["--allow", "edit:"],
        &["--deny", ":x"],
        &["--session", "s-1"],
        &["--permissions-file", "/no/such/permissions.json"],
    ] {
        assert!(split(args(raw)).is_err(), "{raw:?}");
    }
    let (flags, _) = split(args(&["--json", "--output-format", "json"])).expect("agree");
    assert_eq!(flags.output, OutputFormat::Json);
}

#[test]
fn a_permissions_file_is_read_through_the_settings_parser() {
    let dir = std::env::temp_dir().join(format!("trogonai-headless-rules-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("rules.json");
    std::fs::write(&path, br#"{"read":"allow","edit":{"docs/**":"deny"}}"#).expect("write");
    let (flags, _) = split(args(&["--permissions-file", path.to_str().expect("utf-8")])).expect("rules");
    assert!(
        flags
            .rules
            .contains(&PermissionRule::new("read", "*", PermissionAction::Allow))
    );
    assert!(
        flags
            .rules
            .contains(&PermissionRule::new("edit", "docs/**", PermissionAction::Deny))
    );
    std::fs::write(&path, b"[1,2]").expect("write");
    assert!(split(args(&["--permissions-file", path.to_str().expect("utf-8")])).is_err());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn rules_join_the_configuration_document_without_replacing_it() {
    let rules = [PermissionRule::new("edit", "*", PermissionAction::Allow)];
    let (bytes, model) =
        session_configuration(Some(br#"{"defaultModel":"rust/test1"}"#), &rules).expect("valid configuration");
    assert_eq!(model, "rust/test1");
    let document: Value = serde_json::from_slice(&bytes.expect("bytes")).expect("json");
    assert_eq!(document["defaultModel"], "rust/test1");
    assert_eq!(
        document["permissionRules"],
        serde_json::json!([{"permission":"edit","pattern":"*","action":"allow"}])
    );
    assert_eq!(session_configuration(None, &[]).expect("none"), (None, String::new()));
    assert!(session_configuration(Some(b"[]"), &[]).is_err());
    assert!(session_configuration(Some(br#"{"permissionRules":[]}"#), &rules).is_err());
}

#[test]
fn the_saved_mode_joins_the_configuration_unless_it_already_names_one() {
    let document = |bytes: Vec<u8>| serde_json::from_slice::<Value>(&bytes).expect("json");
    assert_eq!(
        document(with_permission_mode(None, PermissionMode::Ask)),
        serde_json::json!({"permissionMode":"ask"})
    );
    assert_eq!(
        document(with_permission_mode(
            Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()),
            PermissionMode::Yolo
        )),
        serde_json::json!({"defaultModel":"rust/test1","permissionMode":"yolo"})
    );
    assert_eq!(
        document(with_permission_mode(
            Some(br#"{"permissionMode":"ask"}"#.to_vec()),
            PermissionMode::Yolo
        )),
        serde_json::json!({"permissionMode":"ask"})
    );
}

#[test]
fn the_permission_settings_document_serializes_to_the_bytes_the_json_macro_produced() {
    let document = permission_settings(serde_json::json!([{"permission":"edit","pattern":"*","action":"allow"}]));
    assert_eq!(
        serde_json::to_string(&document).expect("a document serializes"),
        r#"{"permission":[{"permission":"edit","pattern":"*","action":"allow"}]}"#
    );
}
