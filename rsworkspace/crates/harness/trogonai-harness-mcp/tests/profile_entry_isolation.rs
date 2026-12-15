//! Profile mistakes must not disable unrelated servers or disappear on edits.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_mcp::config_file::parse_profile_document;
use trogonai_harness_mcp::config_store::{add_or_replace_local_server, remove_server_from_path};

const PROFILE: &str = r#"{"mcp":{"good":{"command":"bridge"},"bad-shape":42,"bad\u001bname":{"command":"bridge"},"remote":{"url":"https://example.test/mcp?token=never-print-this"}}}"#;

#[test]
fn valid_profile_siblings_survive_invalid_entries_with_safe_actionable_warnings() {
    let parsed = parse_profile_document(PROFILE).expect("entry errors do not reject the document");
    assert_eq!(parsed.configs.len(), 1);
    assert_eq!(parsed.configs[0].name, "good");
    assert!(!parsed.mutation_allowed);
    let warning = trogonai_harness_mcp::command::render_profile_warning(parsed.diagnostic.expect("entry warning"));
    assert!(warning.contains("bad-shape"), "{warning}");
    assert!(warning.contains("remote"), "{warning}");
    assert!(warning.contains("type") && warning.contains("http"), "{warning}");
    assert!(!warning.contains('\u{1b}') && !warning.contains("never-print-this"));
}

#[test]
fn mutations_do_not_discard_unreadable_siblings() {
    let path = Path::new("/profile/mcp.json");
    for remove in [false, true] {
        let files = MemoryFileSystem::new().with_file(path, PROFILE);
        let result = if remove {
            block_on(remove_server_from_path(&files, path, "good")).map(|_| ())
        } else {
            block_on(add_or_replace_local_server(&files, path, "new", &["bridge".into()]))
        };
        assert!(result.is_err());
        assert_eq!(block_on(files.read_to_string(path)).unwrap(), PROFILE);
    }
}

#[test]
fn invalid_profile_roots_remain_fatal_and_command_only_entries_stay_valid() {
    for text in ["[]", r#"{"mcp":[]}"#, "{"] {
        assert!(parse_profile_document(text).is_err());
    }
    let parsed = parse_profile_document(r#"{"mcp":{"good":{"command":"bridge"}}}"#).unwrap();
    assert_eq!(parsed.configs.len(), 1);
    assert!(parsed.mutation_allowed);
}

#[test]
fn invalid_profile_diagnostics_are_bounded_and_utf8_safe() {
    let mut entries = serde_json::Map::new();
    entries.insert("good".into(), serde_json::json!({"command":"bridge"}));
    for index in 0..100 {
        entries.insert(format!("invalid-{index:03}"), serde_json::Value::Null);
    }
    entries.insert("界".repeat(100), serde_json::Value::Null);
    let document = serde_json::json!({"mcp":entries}).to_string();
    let parsed = parse_profile_document(&document).unwrap();
    assert_eq!(parsed.configs.len(), 1);
    assert!(!parsed.mutation_allowed);
    let warning = trogonai_harness_mcp::command::render_profile_warning(parsed.diagnostic.unwrap());
    assert!(warning.len() < 8_192, "diagnostics stay bounded");
    assert!(warning.contains("additional"), "omitted failures remain visible");
}
