use trogonai_harness_images::budget::CaptureBudget;
use trogonai_harness_types::chat::ImageAttachment;

use super::*;
use crate::fixture::{Collected, active_session, server_state_writing};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\ntrogonai-image-small";

fn handles() -> PromptHandles<trogonai_harness_host::memory::OfflineTransport> {
    let mut state = server_state_writing(Collected::default());
    state.active_session = Some(active_session());
    state.prompt_handles().expect("a session to run in")
}

#[test]
fn a_session_with_no_durable_store_still_snapshots_an_image() {
    let handles = handles();
    assert!(
        handles.session.store.is_none(),
        "the detached fixture session has no durable store"
    );

    let directory = futures_executor::block_on(prompt_image_snapshot_directory(&handles))
        .expect("an embedded session snapshots in memory instead of refusing the image");

    let mut attachment = ImageAttachment {
        id: 1,
        path: String::new(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    };
    futures_executor::block_on(directory.capture_bytes(&mut attachment, PNG, &CaptureBudget::unbounded()))
        .expect("bytes in hand are captured with no native filesystem involved");
    assert!(attachment.snapshot_path.is_some());

    let verified = futures_executor::block_on(directory.load_verified(&attachment, &CaptureBudget::unbounded()))
        .expect("the same turn reads back the bytes it just captured in memory");
    assert_eq!(verified.bytes(), PNG);
}
