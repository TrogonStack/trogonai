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

/// Settings for a store no turn ever migrates anything out of.
#[derive(Debug)]
struct NoMigration;

#[async_trait::async_trait]
impl trogonai_harness_session::migration::MigrationSettings for NoMigration {
    async fn for_workspace(
        &self,
        _workspace_root: &trogonai_harness_session::WorkspaceRoot,
    ) -> trogonai_harness_session::DurableSessionPreferences {
        trogonai_harness_session::DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: trogonai_harness_types::ModelId::new("session/default").expect("a model name"),
            effort: trogonai_harness_types::config::ReasoningEffort::Auto,
            fast_mode: false,
        }
    }
}

fn image_prompt() -> serde_json::Value {
    serde_json::json!({"prompt": [{"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"}]})
}

#[test]
fn an_image_prompt_is_refused_when_the_session_store_is_read_only() {
    let mut state = server_state_writing(Collected::default());
    let mut session = active_session();
    let root = trogonai_harness_session::root::SessionsRoot::over(
        trogonai_harness_host::private_state::PrivateStore::new(
            trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                trogonai_harness_host::Mode::PRIVATE_DIR,
            ),
        ),
        "/profile/sessions",
        trogonai_harness_session::log_markers::OpenMode::ReadOnly,
    );
    session.store = Some(std::rc::Rc::new(trogonai_harness_session::store::SessionStore::new(
        root,
        trogonai_harness_session::WorkspaceRoot::new("/work/project").expect("a workspace root"),
        std::sync::Arc::new(NoMigration),
    )));
    state.active_session = Some(session);
    let handles = state.prompt_handles().expect("a session to run in");

    let mut image = read(&handles, &image_prompt());
    let refused = futures_executor::block_on(capture_prompt_images(&handles, &mut image));
    assert_eq!(refused, Err(PromptInputFailure::UnsupportedPromptImage));

    let mut text_only = read(
        &handles,
        &serde_json::json!({"prompt": [{"type": "text", "text": "hello"}]}),
    );
    futures_executor::block_on(capture_prompt_images(&handles, &mut text_only))
        .expect("a prompt with no image needs no snapshot directory");
}

fn read<Transport>(handles: &PromptHandles<Transport>, params: &serde_json::Value) -> ParsedPromptInput {
    futures_executor::block_on(read_prompt_input(handles, ProtocolVersion::V1, Some(params)))
        .expect("the prompt is read")
}

#[test]
fn an_image_prompt_passes_when_the_session_can_snapshot_it() {
    let handles = handles();

    let mut input = read(&handles, &image_prompt());
    futures_executor::block_on(capture_prompt_images(&handles, &mut input))
        .expect("an embedded session snapshots in memory");
    assert!(input.pending_images.is_empty(), "the image is captured once, here");
    assert_eq!(input.images.len(), 1);
    assert!(input.images[0].snapshot_path.is_some());
}
