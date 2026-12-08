use super::*;
use crate::conversation_event::ConversationEvent;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Mode, PrivateFileHandle, Stat};

struct RangeOnly {
    inner: Box<dyn PrivateFileHandle>,
    early_eof: bool,
}
#[async_trait::async_trait]
impl PrivateFileHandle for RangeOnly {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        self.inner.set_permissions(mode).await
    }
    async fn read_all(&self, _: usize) -> Result<Vec<u8>, HostFailureError> {
        panic!("publication scan must not allocate the whole journal")
    }
    async fn read_range(&self, offset: u64, limit: usize) -> Result<Vec<u8>, HostFailureError> {
        assert!(limit <= 64 * 1024);
        if self.early_eof && offset > 0 {
            return Ok(Vec::new());
        }
        self.inner.read_range(offset, limit.min(32000)).await
    }
    async fn write_all(&mut self, _: &[u8]) -> Result<(), HostFailureError> {
        panic!("read only")
    }
    async fn write_at(&mut self, _: u64, _: &[u8]) -> Result<(), HostFailureError> {
        panic!("read only")
    }
    async fn set_length(&mut self, _: u64) -> Result<(), HostFailureError> {
        panic!("read only")
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        panic!("read only")
    }
    async fn try_lock(&self) -> Result<bool, HostFailureError> {
        panic!("read only")
    }
    fn unlock(&self) {
        panic!("read only")
    }
}

#[test]
fn publication_digest_streams_large_journals_and_refuses_early_eof() {
    futures_executor::block_on(async {
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let mut bytes = Vec::new();
        let mut seq = 0;
        for _ in 0..8 {
            let events = [
                ConversationEvent::User(crate::conversation_event::ConversationUser {
                    text: "x".repeat(100000),
                    images: Vec::new(),
                    work_id: None,
                    message_id: None,
                    operations: Vec::new(),
                }),
                ConversationEvent::Assistant(crate::conversation_event::ConversationAssistant {
                    text: "reply".to_owned(),
                    provider_replay: None,
                    standalone_response: true,
                }),
                ConversationEvent::TurnCompleted(crate::conversation_event::ConversationTurnCompleted {
                    definition: None,
                    files: Vec::new(),
                    turn_summary: None,
                }),
            ];
            for event in events {
                seq += 1;
                let envelope = crate::conversation_event::ConversationEnvelope {
                    compatibility_usage_totals: None,
                    schema_version: 3,
                    seq,
                    timestamp_ms: 0,
                    event,
                };
                let line = crate::conversation_event::encode_conversation_frame(&envelope).unwrap();
                assert!(crate::conversation_event::decode_conversation_envelope(&line).is_ok());
                bytes.extend_from_slice(line.as_bytes());
            }
        }
        assert!(bytes.len() > crate::store_types::MAX_SESSION_BYTES);
        home.put_file(EVENTS_FILE, bytes.clone(), Mode::PRIVATE_FILE);
        for early_eof in [false, true] {
            let inner = open_session_file(home.as_ref(), EVENTS_FILE, OpenMode::ReadOnly)
                .await
                .unwrap()
                .unwrap();
            let result = scan_journal_publication(&RangeOnly { inner, early_eof }).await;
            if early_eof {
                assert!(result.is_err());
            } else {
                let (digest, scan) = result.unwrap();
                assert_eq!(digest, trogonai_harness_types::ContentHash::of(&bytes));
                assert!(scan.publication.is_none());
                assert!(scan.canonical.is_none());
                assert_eq!(scan.last_seq, 24);
                assert_eq!(scan.bytes, bytes.len() as u64);
            }
        }
    });
}
