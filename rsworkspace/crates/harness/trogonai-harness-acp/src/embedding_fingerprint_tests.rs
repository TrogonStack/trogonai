use super::*;
use futures_executor::block_on;
use trogonai_harness_agent::portable_journal::{InputKind, Journal, JournalEvent, JournalInput, JournalInputId};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamProvider};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::memory::{MemoryJournalStore, OfflineTransport};

fn image() -> PromptImage {
    PromptImage {
        bytes: b"fingerprint image".to_vec(),
        media_type: "image/png".to_owned(),
    }
}

fn image_reference(image: &PromptImage) -> SteerImageRef {
    SteerImageRef {
        sha256_hex: ContentHash::of(&image.bytes).to_string(),
        media_type: image.media_type.clone(),
        byte_length: image.bytes.len() as u64,
    }
}

fn colliding_text(text: &str, image: &PromptImage) -> String {
    format!(
        "{text}\0{}:{}:{}",
        ContentHash::of(&image.bytes),
        image.media_type,
        image.bytes.len(),
    )
}

#[test]
fn prompt_receipts_distinguish_literal_image_metadata_from_attached_images() {
    let image = image();
    let literal = colliding_text("describe", &image);
    for image_first in [false, true] {
        let runtime = tests::runtime();
        let (first_text, first_images, retry_text, retry_images) = if image_first {
            ("describe", std::slice::from_ref(&image), literal.as_str(), &[][..])
        } else {
            (literal.as_str(), &[][..], "describe", std::slice::from_ref(&image))
        };
        let (first, first_task) = block_on(runtime.prompt("same-id", first_text, first_images));
        assert_eq!(first.disposition, Disposition::Pending);
        assert!(first_task.is_some());
        let (exact, exact_task) = block_on(runtime.prompt("same-id", first_text, first_images));
        assert_eq!(exact, first);
        assert!(exact_task.is_none());
        let (changed, changed_task) = block_on(runtime.prompt("same-id", retry_text, retry_images));
        assert_eq!(changed.disposition, Disposition::Rejected);
        assert_eq!(
            changed.message.as_deref(),
            Some("request id already names different input")
        );
        assert!(changed_task.is_none());
    }
}

struct PendingProvider;

#[async_trait::async_trait]
impl StreamProvider for PendingProvider {
    async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
        std::future::pending().await
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn active_runtime(journal: Option<Arc<MemoryJournalStore>>) -> (SessionRuntime<OfflineTransport>, TurnTask) {
    let runtime = tests::runtime_with_handler(Rc::new(crate::prompt::handle_prompt::AcpPromptHandler));
    {
        let mut state = block_on(runtime.state.lock());
        state.connection.borrow_mut().workspace_root = Some(runtime.active.settings().workspace_root.clone());
        Rc::get_mut(&mut state.cfg).unwrap().stream_provider = Some(Arc::new(PendingProvider));
    }
    if let Some(store) = journal {
        block_on(runtime.attach_journal(store, JournalId::new("durable-steer").unwrap())).unwrap();
    }
    let (receipt, task) = block_on(runtime.prompt("active-turn", "hold this turn", &[]));
    assert_eq!(receipt.disposition, Disposition::Pending);
    let mut task = task.unwrap();
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(task.as_mut().poll(&mut context).is_pending());
    (runtime, task)
}

#[test]
fn steer_receipts_cannot_replay_a_text_acceptance_for_an_image_bearing_retry() {
    let image = image();
    let literal = colliding_text("guide", &image);
    let reference = image_reference(&image);
    let (runtime, _task) = active_runtime(None);
    let first = runtime.steer("same-id", &literal, &[]);
    assert_eq!(first.disposition, Disposition::Accepted);
    assert_eq!(runtime.steer("same-id", &literal, &[]), first);
    let changed = runtime.steer("same-id", "guide", &[reference]);
    assert_eq!(changed.disposition, Disposition::Rejected);
    assert_eq!(
        changed.message.as_deref(),
        Some("request id already names different input")
    );
}

#[test]
fn retained_prompt_and_follow_up_records_rebuild_unambiguous_receipts() {
    let store = Arc::new(MemoryJournalStore::default());
    let id = JournalId::new("legacy-fingerprint-inputs").unwrap();
    let image = image();
    let mut journal = block_on(Journal::open(store.clone(), id.clone())).unwrap();
    // Existing journals retain source blocks, not receipt hashes.
    for (name, kind, text) in [
        (
            "prompt/old-prompt",
            InputKind::FollowUp,
            serde_json::json!([
                {"type":"text", "text":"describe"},
                {"type":"image", "data":"ZmluZ2VycHJpbnQgaW1hZ2U=", "mimeType":"image/png"}
            ])
            .to_string(),
        ),
        (
            "follow_up/old-follow-up",
            InputKind::FollowUp,
            serde_json::json!([
                {"type":"text", "text":"describe"},
                {"type":"image", "data":"ZmluZ2VycHJpbnQgaW1hZ2U=", "mimeType":"image/png"}
            ])
            .to_string(),
        ),
    ] {
        block_on(journal.append(JournalEvent::InputAccepted(JournalInput {
            id: JournalInputId::new(name).unwrap(),
            kind,
            text,
            operation: None,
        })))
        .unwrap();
    }
    drop(journal);
    let runtime = tests::runtime();
    block_on(runtime.attach_journal(store, id)).unwrap();
    let (same, task) = block_on(runtime.prompt("old-prompt", "describe", std::slice::from_ref(&image)));
    assert_eq!(same.disposition, Disposition::Accepted);
    assert!(task.is_none());
    assert_eq!(
        block_on(runtime.follow_up("old-follow-up", "describe", std::slice::from_ref(&image))).disposition,
        Disposition::Accepted
    );
    let (changed, task) = block_on(runtime.prompt("old-prompt", &colliding_text("describe", &image), &[]));
    assert_eq!(changed.disposition, Disposition::Rejected);
    assert!(task.is_none());
    assert_eq!(
        block_on(runtime.follow_up("old-follow-up", &colliding_text("describe", &image), &[])).disposition,
        Disposition::Rejected
    );
    assert_eq!(block_on(runtime.journal_state()).unwrap().inputs().len(), 2);
}

#[test]
fn durable_steer_receipts_rebuild_from_retained_raw_text_without_image_aliases() {
    let store = Arc::new(MemoryJournalStore::default());
    let image = image();
    let literal = colliding_text("guide", &image);
    let (runtime, task) = active_runtime(Some(store.clone()));
    let first = block_on(runtime.steer_durable("same-id", &literal, &[]));
    assert_eq!(first.disposition, Disposition::Accepted);
    assert_eq!(block_on(runtime.steer_durable("same-id", &literal, &[])), first);
    block_on(runtime.snapshot_journal()).unwrap();
    drop(task);
    drop(runtime);
    let restored = tests::runtime();
    block_on(restored.attach_journal(store, JournalId::new("durable-steer").unwrap())).unwrap();
    assert_eq!(block_on(restored.steer_durable("same-id", &literal, &[])), first);
    let changed = block_on(restored.steer_durable("same-id", "guide", &[image_reference(&image)]));
    assert_eq!(changed.disposition, Disposition::Rejected);
    assert_eq!(
        changed.message.as_deref(),
        Some("request id already names different input")
    );
    assert_eq!(restored.result("same-id"), first);
}

#[test]
fn framing_preserves_the_existing_unescaped_prompt_byte_budget() {
    let image = image();
    for images in [&[][..], std::slice::from_ref(&image)] {
        let runtime = tests::runtime();
        let image_bytes = images.iter().fold(0, |sum, image| {
            sum + 3
                + ContentHash::of(&image.bytes).to_string().len()
                + image.media_type.len()
                + image.bytes.len().to_string().len()
        });
        let mut text = "é\0".to_owned();
        text.push_str(&"x".repeat(MAX_PROMPT_BYTES - image_bytes - text.len()));
        let (first, task) = block_on(runtime.prompt("at-limit", &text, images));
        assert_eq!(first.disposition, Disposition::Pending);
        assert!(task.is_some());
        let (exact, retry_task) = block_on(runtime.prompt("at-limit", &text, images));
        assert_eq!(exact, first);
        assert!(retry_task.is_none());
        text.push('x');
        let (oversized, oversized_task) = block_on(runtime.prompt("over-limit", &text, images));
        assert_eq!(oversized.disposition, Disposition::Rejected);
        assert_eq!(
            oversized.message.as_deref(),
            Some("invalid request id or oversized input")
        );
        assert!(oversized_task.is_none());
    }
}
