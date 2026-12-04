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
