//! Image retention for an accepted prompt that has not committed a history turn.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/native_image_disk.rs"]
mod native_image_disk;
mod support;
#[allow(dead_code, reason = "shared disk fixture also supports tool and ACP acceptance")]
#[path = "support/wasm_restart_disk.rs"]
mod wasm_restart_disk;

use std::collections::BTreeMap;
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::{EventStream, ProviderAdmission, ProviderError, ProviderRequest};
use trogonai_harness_session::durable_state::{
    DurableSessionPreferences, DurableSessionState, ProviderAttempts, RecoveryCheckpoint,
    RecoveryCheckpointDisposition, RecoveryToolState,
};
use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::session_envelope::{decode_session_envelope, encode_session_envelope};
use trogonai_harness_session::{DurableBytes, TurnAuthority};
use trogonai_harness_types::{
    ContentHash, ExecutionMemory, ImageAttachment, ModelId, ModelRecoveryAction, ModelRecoveryCause, ProviderId,
    SessionId, UnixMillis, UserTurn,
};
use trogonai_harness_wasmtime_host::SessionBackend;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError;
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    Disposition, EmbeddedImage, InlineImage,
};
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, embed, embed_linker, engine, store,
};
use wasm_restart_disk::Disk;
use wasmtime::component::Component;

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
const PROMPT: &str = "retain this accepted image while the provider is pending";

fn png() -> Vec<u8> {
    trogonai_harness_text::base64::decode(PNG).unwrap()
}

fn checkpoint() -> RecoveryCheckpoint {
    let digest = ContentHash::of(&png()).to_string();
    let mut user = UserTurn::new(PROMPT);
    user.images.push(ImageAttachment {
        id: 1,
        path: "unopened-source.png".into(),
        media_type: "image/png".into(),
        snapshot_path: Some(format!("images/image-1-{}.bin", &digest[..16])),
        snapshot_sha256: Some(digest),
    });
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::MIN,
        user,
        assistant_source: DurableBytes::new(Vec::new()),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::Paused,
        tool_state: RecoveryToolState::None,
        authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("rust/test1").unwrap()),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::restored(NonZeroUsize::new(3).unwrap(), 0, true).unwrap(),
    }
}

#[tokio::test]
async fn native_checkpoint_only_image_envelope_reopens_with_exact_bytes_and_tombstones() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let id = SessionId::new("checkpoint-image")?;
    let checkpoint = checkpoint();
    let digest = checkpoint.user.images[0].snapshot_sha256.clone().unwrap();
    let mut state = DurableSessionState::new(
        id.clone(),
        WorkspaceRoot::new(disk.workspace.to_string_lossy().as_ref()).unwrap(),
        UnixMillis::new(0),
        DurableSessionPreferences::new(ModelId::new("rust/test1")?),
    );
    state.updated_at = UnixMillis::new(1);
    state.recovery_checkpoint = Some(checkpoint.clone());
    let mut encoded = String::new();
    encode_state(&mut encoded, &state)?;
    let expected = BTreeMap::from([(digest.clone(), png())]);
    let envelope = encode_session_envelope(&encoded, &expected, &[]);
    let backend = disk.backend().await?;
    let revision = backend
        .session_commit(&disk.scope(), id.to_string(), envelope.into_bytes(), None)
        .await
        .map_err(|error| anyhow::anyhow!("checkpoint-only image commit: {error:?}"))?;
    drop(backend);
    let backend = disk.backend().await?;
    let loaded = backend
        .session_load(&disk.scope(), id.to_string())
        .await
        .map_err(|error| anyhow::anyhow!("checkpoint-only image load: {error:?}"))?
        .unwrap();
    assert_eq!(loaded.revision, revision);
    let (restored, images, notices) = decode_session_envelope(std::str::from_utf8(&loaded.value)?);
    let restored = decode_state(&restored, Default::default())?;
    assert!(restored.history.is_empty());
    assert_eq!(restored.recovery_checkpoint, Some(checkpoint.clone()));
    assert_eq!(images, expected);
    assert!(notices.is_empty());
    assert_eq!(ContentHash::of(&images[&digest]).to_string(), digest);

    for path in ["../escape", "/outside/image.bin"] {
        let mut invalid = state.clone();
        invalid.recovery_checkpoint.as_mut().unwrap().user.images[0].snapshot_path = Some(path.into());
        let mut invalid_state = String::new();
        encode_state(&mut invalid_state, &invalid)?;
        let invalid_envelope = encode_session_envelope(&invalid_state, &expected, &[]);
        assert_eq!(
            backend
                .session_commit(
                    &disk.scope(),
                    id.to_string(),
                    invalid_envelope.into_bytes(),
                    Some(revision.clone()),
                )
                .await,
            Err(SessionError::InvalidRecord)
        );
    }
    let tombstone = encode_session_envelope(&encoded, &BTreeMap::new(), std::slice::from_ref(&digest));
    let next = backend
        .session_commit(
            &disk.scope(),
            id.to_string(),
            tombstone.into_bytes(),
            Some(revision.clone()),
        )
        .await
        .map_err(|error| anyhow::anyhow!("checkpoint image tombstone: {error:?}"))?;
    assert_ne!(next, revision);
    drop(backend);
    let loaded = disk
        .backend()
        .await?
        .session_load(&disk.scope(), id.to_string())
        .await
        .map_err(|error| anyhow::anyhow!("checkpoint tombstone reopen: {error:?}"))?
        .unwrap();
    let (restored, images, notices) = decode_session_envelope(std::str::from_utf8(&loaded.value)?);
    assert!(images.is_empty());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].sha256_hex, digest);
    let restored = decode_state(&restored, Default::default())?;
    assert!(restored.history.is_empty());
    assert_eq!(restored.recovery_checkpoint, Some(checkpoint));
    Ok(())
}

struct HeldImageProvider {
    calls: AtomicUsize,
    pending: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl HostProviderBackend for HeldImageProvider {
    async fn model_catalog(&self) -> Result<Vec<trogonai_harness_gateway::model_catalog::CatalogEntry>, ProviderError> {
        Ok(vec![trogonai_harness_gateway::model_catalog::CatalogEntry {
            name: None,
            id: ModelId::new("rust/test1").unwrap(),
            model_type: "language".into(),
            released: 0,
            has_tool_use: false,
            has_reasoning: false,
            reasoning_efforts: vec![],
            supports_fast_mode: false,
            premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
            has_vision: true,
            has_file_input: false,
            has_web_search: false,
            has_explicit_caching: false,
            has_implicit_caching: false,
            context_window: 100_000,
            max_tokens: 4096,
            web_search_price: None,
        }])
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").unwrap()])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        assert_eq!(self.calls.fetch_add(1, Ordering::SeqCst), 0);
        let user = request
            .messages
            .iter()
            .position(|message| matches!(message, trogonai_harness_types::Message::User { .. }))
            .unwrap();
        let images = request.images.for_message(user);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].media_type(), "image/png");
        assert_eq!(images[0].bytes(), png());
        let pending = self.pending.clone();
        Ok(Box::pin(futures_util::stream::poll_fn(move |_| {
            pending.notify_one();
            Poll::Pending
        })))
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built core and embed components")]
#[tokio::test]
async fn built_guest_pending_image_prompt_is_durable_before_provider_completion() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let provider = Arc::new(HeldImageProvider {
        calls: AtomicUsize::new(0),
        pending: Arc::new(tokio::sync::Notify::new()),
    });
    let engine = engine()?;
    let component = Component::from_file(
        &engine,
        support::required_component("trogonai-embed.wasm").expect("embed component"),
    )?;
    let backend = disk.backend().await?;
    let state = HostState::native(
        HostStores::in_memory().with_sessions(backend.clone()),
        NativeCapabilityOptions::default().with_workspace_info(disk.info()),
    )
    .with_store_scope(disk.scope())
    .with_provider_service(support::host_provider_service(provider.clone()));
    let mut guest = store(&engine, state);
    let instance = embed::Embed::instantiate_async(&mut guest, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = guest
        .run_concurrent(async |a| {
            agent
                .call_open(a, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let id = guest
        .run_concurrent(async |a| agent.session().call_id(a, session).await)
        .await??;
    let receipt = guest
        .run_concurrent(async |a| {
            agent
                .session()
                .call_prompt(
                    a,
                    session,
                    "image-pending".into(),
                    PROMPT.into(),
                    vec![EmbeddedImage::Inline(InlineImage {
                        media_type: "image/png".into(),
                        bytes: png(),
                    })],
                )
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);
    tokio::time::timeout(
        Duration::from_secs(20),
        guest.run_concurrent(async |_| provider.pending.notified().await),
    )
    .await??;
    drop(guest);
    drop(backend);
    let restored = disk
        .backend()
        .await?
        .session_load(&disk.scope(), id.clone())
        .await
        .map_err(|error| anyhow::anyhow!("pending image reopen: {error:?}"))?
        .unwrap();
    let (state, images, notices) = decode_session_envelope(std::str::from_utf8(&restored.value)?);
    let state = decode_state(&state, Default::default())?;
    assert!(state.history.is_empty());
    let checkpoint = state.recovery_checkpoint.expect("durable accepted image prompt");
    assert_eq!(checkpoint.user.text, format!("{PROMPT}\n[Image #1]"));
    assert_eq!(checkpoint.user.images.len(), 1);
    let image = &checkpoint.user.images[0];
    assert_eq!(image.id, 1);
    assert_eq!(image.media_type, "image/png");
    let digest = image.snapshot_sha256.as_ref().unwrap();
    assert_eq!(ContentHash::of(&png()).to_string(), *digest);
    assert_eq!(images.get(digest), Some(&png()));
    assert!(notices.is_empty());
    wasm_restart_disk::reopen_core(&disk, &id, provider.clone(), None).await?;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    Ok(())
}
