use futures_executor::block_on;
use std::sync::Arc;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode;

use super::*;

fn capability() -> SessionChildCapability {
    let dir = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR) as Arc<dyn PrivateDirHandle>;
    block_on(SessionChildCapability::init(dir, "/s", Mode::Writable)).expect("a capability over a private directory")
}

fn identity(server: &str, tool: &str, title: Option<&str>) -> ToolIdentity {
    ToolIdentity {
        server: server.to_owned(),
        tool: tool.to_owned(),
        title: title.map(str::to_owned),
    }
}

#[test]
fn round_trips_and_skips_unchanged_names() {
    let mut record = Record::new();
    block_on(record.remember(
        None,
        "mcp_mini_browser_navigate",
        identity("mini", "browser_navigate", Some("Navigate")),
    ))
    .expect("room for a new name");
    block_on(record.remember(None, "mcp_mini_browser_read", identity("mini", "browser_read", None)))
        .expect("room for a new name");
    block_on(record.remember(None, "mcp_mini_browser_read", identity("mini", "browser_read", None)))
        .expect("an unchanged name is not an error");
    assert_eq!(2, record.len());

    let bytes = serialize(&record.entries);
    let restored = parse(bytes.as_bytes()).expect("a valid record");

    let navigate = restored
        .lookup("mcp_mini_browser_navigate")
        .expect("a remembered identity");
    assert_eq!("mini", navigate.server);
    assert_eq!("browser_navigate", navigate.tool);
    assert_eq!(Some("Navigate".to_owned()), navigate.title);
    let read = restored.lookup("mcp_mini_browser_read").expect("a remembered identity");
    assert_eq!(None, read.title);
    assert_eq!(None, restored.lookup("read_file"));
}

#[test]
fn rejects_malformed_entries_and_control_character_titles() {
    assert_eq!(None, parse(b"[]"));
    assert_eq!(None, parse(br#"{"mcp_a_b":{"server":"a"}}"#));

    let record = parse(br#"{"mcp_a_b":{"server":"a","tool":"b","title":"bad\u001btitle"}}"#)
        .expect("the entry itself is well-formed");
    let identity = record.lookup("mcp_a_b").expect("a remembered identity");
    assert_eq!(None, identity.title);
}

#[test]
fn refuses_names_that_would_outgrow_the_stored_record() {
    let mut record = Record::new();
    let server_name = "s".repeat(4096);

    let mut accepted = 0;
    let mut full_name = None;
    for index in 0..MAX_ENTRIES {
        let name = format!("mcp_s_tool_{index}");
        match block_on(record.remember(None, &name, identity(&server_name, "tool", None))) {
            Ok(()) => accepted += 1,
            Err(RememberError::RecordFull) => {
                full_name = Some(name);
                break;
            }
        }
    }
    let full_name = full_name.expect("the record eventually refuses a new name");

    assert_eq!(accepted, record.len());
    assert_eq!(None, record.lookup(&full_name));
    let bytes = serialize(&record.entries);
    assert!(bytes.len() <= MAX_BYTES);
}

#[test]
fn a_persisted_record_survives_a_restore() {
    let mut cap = capability();
    let mut record = Record::new();
    block_on(record.remember(
        Some(&mut cap),
        "mcp_mini_browser_navigate",
        identity("mini", "browser_navigate", Some("Navigate")),
    ))
    .expect("room for a new name");

    let restored = block_on(Record::load(&mut cap)).expect("a readable record");
    assert_eq!(
        Some(&identity("mini", "browser_navigate", Some("Navigate"))),
        restored.lookup("mcp_mini_browser_navigate")
    );
}

#[test]
fn a_session_with_no_persisted_record_loads_empty() {
    let mut cap = capability();
    let restored = block_on(Record::load(&mut cap)).expect("a readable record");
    assert!(restored.is_empty());
}
