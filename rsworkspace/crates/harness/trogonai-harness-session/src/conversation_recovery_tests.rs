use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

fn store_with_events(bytes: &[u8]) -> PrivateStore {
    let dir = MemoryPrivateDir::new();
    dir.put_file(EVENTS_FILE, bytes.to_vec(), Mode::PRIVATE_FILE);
    PrivateStore::new(dir)
}

const PREFIX: &str = concat!(
    r#"{"schema_version":1,"seq":1,"timestamp_ms":1,"event":{"user":{"text":"fact","images":[]}}}"#,
    "\n",
    r#"{"schema_version":1,"seq":2,"timestamp_ms":1,"event":{"assistant":{"text":"saved"}}}"#,
    "\n",
    r#"{"schema_version":1,"seq":3,"timestamp_ms":1,"event":{"turn_completed":{}}}"#,
    "\n"
);

#[test]
fn conversation_recovery_boundary_validates_prefix_and_never_edits_source() {
    block_on(async {
        let suffixes = [
            "{",
            "invalid\n",
            concat!(
                r#"{"schema_version":1,"seq":99,"timestamp_ms":1,"event":{"user":{"text":"wrong sequence","images":[]}}}"#,
                "\n"
            ),
            concat!(
                r#"{"schema_version":1,"seq":4,"timestamp_ms":1,"event":{"context_checkpoint":{"covers_through_seq":9,"summary":"invalid coverage"}}}"#,
                "\n"
            ),
            concat!(
                r#"{"schema_version":1,"seq":4,"timestamp_ms":1,"event":{"user":{"text":"unfinished batch","images":[]}}}"#,
                "\n",
                r#"{"schema_version":1,"seq":5,"timestamp_ms":1,"event":{"tool_call":{"call_id":"one","tool_name":"shell","arguments_json":"{}"}}}"#,
                "\n",
                r#"{"schema_version":1,"seq":6,"timestamp_ms":1,"event":{"tool_call":{"call_id":"two","tool_name":"shell","arguments_json":"{}"}}}"#,
                "\n",
                r#"{"schema_version":1,"seq":7,"timestamp_ms":1,"event":{"interrupted":{"reason":"failed"}}}"#,
                "\n",
                "invalid\n"
            ),
        ];
        for suffix in suffixes {
            let mut bytes = PREFIX.as_bytes().to_vec();
            bytes.extend_from_slice(suffix.as_bytes());
            let store = store_with_events(&bytes);
            let boundary = find_conversation_recovery_boundary(&store).await.expect("boundary");
            assert_eq!(boundary.bytes, PREFIX.len() as u64);
            assert_eq!(boundary.seq, 3);
            assert!(!boundary.turn_open);
        }
        let healthy = store_with_events(PREFIX.as_bytes());
        assert_eq!(
            find_conversation_recovery_boundary(&healthy).await,
            Err(ConversationRecoveryError::NotNeeded)
        );
        let invalid = store_with_events(b"invalid\n");
        assert_eq!(
            find_conversation_recovery_boundary(&invalid).await,
            Err(ConversationRecoveryError::BoundaryInvalid)
        );
    });
}

fn metadata_at(schema: u8, logical_reader: bool) -> String {
    let mut metadata = crate::session_metadata::SessionMetadata::new(
        trogonai_harness_types::SessionId::new("s1").expect("a session name"),
        crate::layout::WorkspaceRoot::new("/work").expect("a project directory"),
        crate::layout::WorkspaceRoot::new("/work").expect("a project directory"),
        trogonai_harness_types::UnixMillis::new(10),
        trogonai_harness_types::ModelId::new("rust/test1").expect("a model name"),
    );
    metadata.require_schema(schema);
    if logical_reader {
        metadata.require_read_projection();
    }
    crate::session_metadata::encode_session_metadata(&metadata).expect("metadata encodes")
}

#[test]
fn a_session_whose_turns_name_their_definition_is_recovered_unless_it_needs_the_logical_reader() {
    block_on(async {
        let mut torn = PREFIX.as_bytes().to_vec();
        torn.extend_from_slice(b"{");
        for (logical_reader, refused) in [(false, false), (true, true)] {
            let dir = MemoryPrivateDir::new();
            dir.put_file(EVENTS_FILE, torn.clone(), Mode::PRIVATE_FILE);
            let manifest = metadata_at(
                crate::session_metadata::TURN_DEFINITION_METADATA_SCHEMA_VERSION,
                logical_reader,
            );
            dir.put_file(
                crate::log_markers::MANIFEST_FILE,
                manifest.into_bytes(),
                Mode::PRIVATE_FILE,
            );
            let found = find_conversation_recovery_boundary(&PrivateStore::new(dir)).await;
            assert_eq!(
                found == Err(ConversationRecoveryError::BoundaryInvalid),
                refused,
                "logical reader {logical_reader}: {found:?}"
            );
        }
    });
}
